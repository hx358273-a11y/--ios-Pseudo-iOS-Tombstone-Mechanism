//! L5 collector：把 `dumpsys` 的輸出解析成 [`L5Snapshot`]（契約 §7.4、D25、D26）。
//!
//! 執行緒模型（D41）：collector 由主迴圈每 `min_interval_ms`（預設 2s）呼叫一次，
//! 不自己開執行緒；`dumpsys` 仍是最貴的操作，因此：
//! - 全域限速 `min_interval_ms`（預設 2000ms）；
//! - 每輪最多 `max_commands_per_cycle`（預設 2）個子命令，其餘下一輪補；
//! - 單指令 `dumpsys_timeout_ms`（預設 3000ms）、輸出上限 2MB；
//! - 任何來源解析失敗 → 快照 `available=false`（L5 會回 `Unknown` → 不凍結），
//!   直到該來源連續失敗 `max_failures`（預設 10）次才**自動停用並產生 issue**（D26），
//!   避免單一 ROM 差異讓模組永遠不能凍結。
//!
//! 已實作的來源：`audio`（播放中）、`media_session`（播放中）、`telephony.registry`
//! （通話中）、`power`（Wake Locks）。其餘（VPN／無障礙／懸浮窗／下載…）尚未實作，
//! 屬於契約 §17 A11 的待驗證項，不會假裝有資料。

use std::collections::HashMap;

use crate::filter::L5Snapshot;
use crate::model::{ExemptReason, Issue, IssueCode};
use crate::util::shell::Shell;

/// 收集器設定（對應 `settings.l5`）。
#[derive(Debug, Clone, Copy)]
pub struct CollectorConfig {
    pub min_interval_ms: u64,
    pub max_commands_per_cycle: u32,
    pub dumpsys_timeout_ms: u64,
    pub max_failures: u32,
    pub max_output_bytes: usize,
}

impl Default for CollectorConfig {
    fn default() -> Self {
        CollectorConfig {
            min_interval_ms: 2_000,
            max_commands_per_cycle: 2,
            dumpsys_timeout_ms: 3_000,
            max_failures: 10,
            max_output_bytes: 2 * 1024 * 1024,
        }
    }
}

/// 資料來源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Audio,
    MediaSession,
    Telephony,
    Power,
}

impl Source {
    pub const ALL: [Source; 4] = [
        Source::Audio,
        Source::MediaSession,
        Source::Telephony,
        Source::Power,
    ];

    /// `dumpsys` 的子命令。
    pub fn service(self) -> &'static str {
        match self {
            Source::Audio => "audio",
            Source::MediaSession => "media_session",
            Source::Telephony => "telephony.registry",
            Source::Power => "power",
        }
    }

    /// 這個來源產生的豁免原因。
    pub fn reason(self) -> ExemptReason {
        match self {
            Source::Audio => ExemptReason::AudioActive,
            Source::MediaSession => ExemptReason::MediaSessionActive,
            Source::Telephony => ExemptReason::CallActive,
            Source::Power => ExemptReason::WakelockHeld,
        }
    }
}

/// 一次收集的結果。
#[derive(Debug, Clone)]
pub struct CollectionResult {
    pub snapshot: L5Snapshot,
    pub issues: Vec<Issue>,
    /// 這一輪實際執行的指令數（診斷用）。
    pub commands_run: u32,
}

/// L5 收集器（有狀態：記錄各來源的連續失敗次數）。
pub struct L5Collector<'a> {
    shell: &'a dyn Shell,
    config: CollectorConfig,
    failures: HashMap<Source, u32>,
    /// 已自動停用的來源（D26）。
    disabled: HashMap<Source, &'static str>,
    /// 下一次可以取樣的時刻（限速）。
    pub next_allowed_ms: u64,
    /// 輪替用的起始索引，避免每輪都只跑前兩個來源。
    cursor: usize,
}

impl<'a> L5Collector<'a> {
    pub fn new(shell: &'a dyn Shell, config: CollectorConfig) -> Self {
        L5Collector {
            shell,
            config,
            failures: HashMap::new(),
            disabled: HashMap::new(),
            next_allowed_ms: 0,
            cursor: 0,
        }
    }

    /// 已停用的來源（UI 顯示用）。
    pub fn disabled_sources(&self) -> Vec<&'static str> {
        self.disabled
            .iter()
            .map(|(source, reason)| {
                let _ = reason;
                source.service()
            })
            .collect()
    }

    /// 是否該跑了（限速）。
    pub fn due(&self, now_ms: u64) -> bool {
        now_ms >= self.next_allowed_ms
    }

    /// 執行一輪取樣。
    ///
    /// `now_ms` 為單調時間；`packages` 是「套件名 → uid」對照（`media_session`／
    /// wakelock 的輸出只有套件名，需要回推 uid）。
    pub fn collect(&mut self, now_ms: u64, packages: &HashMap<String, u32>) -> CollectionResult {
        let mut snapshot = L5Snapshot {
            taken_ts_ms: now_ms,
            facts: Vec::new(),
            available: true,
        };
        let mut issues = Vec::new();
        let mut commands_run = 0u32;

        let sources: Vec<Source> = Source::ALL.to_vec();
        let budget = self.config.max_commands_per_cycle.max(1) as usize;
        let start = self.cursor % sources.len();
        let mut ordered: Vec<Source> = sources[start..].to_vec();
        ordered.extend_from_slice(&sources[..start]);
        self.cursor = (self.cursor + budget) % sources.len();

        for source in ordered.into_iter().take(budget) {
            if self.disabled.contains_key(&source) {
                continue;
            }
            commands_run += 1;
            let text = match self.shell.run(
                "/system/bin/dumpsys",
                &[source.service()],
                self.config.dumpsys_timeout_ms,
            ) {
                Ok(out) if out.ok => out.stdout,
                Ok(out) => {
                    self.note_failure(
                        source,
                        &mut issues,
                        &format!("dumpsys 退出碼 {:?}", out.code),
                    );
                    snapshot.available = false;
                    continue;
                }
                Err(err) => {
                    self.note_failure(source, &mut issues, &err.message);
                    snapshot.available = false;
                    continue;
                }
            };
            if text.len() > self.config.max_output_bytes {
                self.note_failure(source, &mut issues, "輸出過大");
                snapshot.available = false;
                continue;
            }
            match parse_source(source, &text, packages) {
                Some(uids) => {
                    self.failures.remove(&source);
                    for uid in uids {
                        if !snapshot
                            .facts
                            .iter()
                            .any(|(u, r)| *u == uid && *r == source.reason())
                        {
                            snapshot.facts.push((uid, source.reason()));
                        }
                    }
                }
                None => {
                    self.note_failure(source, &mut issues, "輸出無法解析");
                    snapshot.available = false;
                }
            }
        }

        self.next_allowed_ms = now_ms.saturating_add(self.config.min_interval_ms);
        CollectionResult {
            snapshot,
            issues,
            commands_run,
        }
    }

    fn note_failure(&mut self, source: Source, issues: &mut Vec<Issue>, detail: &str) {
        let count = self.failures.entry(source).or_insert(0);
        *count += 1;
        if *count >= self.config.max_failures {
            // D26：連續失敗太多次 → 停用該來源（不再讓 L5 卡住整個模組）。
            self.disabled.insert(source, "repeated_failure");
            issues.push(Issue::warn(
                IssueCode::L5Unavailable,
                format!(
                    "{} 連續 {} 次取樣失敗（{detail}），已自動停用此豁免來源",
                    source.service(),
                    count
                ),
            ));
        }
    }
}

/// 解析單一來源；`None` 代表「無法解析」（不是「沒有活動」）。
pub fn parse_source(
    source: Source,
    text: &str,
    packages: &HashMap<String, u32>,
) -> Option<Vec<u32>> {
    match source {
        Source::Audio => parse_audio(text),
        Source::MediaSession => parse_media_session(text, packages),
        Source::Telephony => parse_telephony(text),
        Source::Power => parse_wakelocks(text, packages),
    }
}

/// 從一行文字抓 `uid:<n>` 或 `uid/<n>`。
fn uid_in_line(line: &str) -> Option<u32> {
    for marker in ["uid:", "uid/", "u/uid:"] {
        if let Some(pos) = line.find(marker) {
            let digits: String = line[pos + marker.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if let Ok(uid) = digits.parse::<u32>() {
                return Some(uid);
            }
        }
    }
    None
}

/// `dumpsys audio`：找 `state:started`／`state:playing` 的行，抓同行 uid。
///
/// 若整份輸出完全沒有 `uid:`／`uid/`，視為「格式不符」（`None`）。
pub fn parse_audio(text: &str) -> Option<Vec<u32>> {
    if !text.contains("uid") && !text.contains("PlaybackActivity") {
        return None;
    }
    let mut out = Vec::new();
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let playing = lower.contains("state:started")
            || lower.contains("state:playing")
            || lower.contains("state=started");
        if !playing {
            continue;
        }
        if let Some(uid) = uid_in_line(line) {
            out.push(uid);
        }
    }
    Some(out)
}

/// `dumpsys media_session`：找 `state=PlaybackState {state=3` 並以 `package=` 回推 uid。
pub fn parse_media_session(text: &str, packages: &HashMap<String, u32>) -> Option<Vec<u32>> {
    if !text.contains("package=") && !text.contains("MediaSession") && !text.contains("Session") {
        return None;
    }
    // dumpsys 的版面差異很大：套件名可能在 session 標頭行，狀態在後幾行。
    // 因此追蹤「最近的套件名」，狀態行若自己沒有 `package=` 就用它。
    let mut current: Option<String> = None;
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        // 1. 明確的 package= 欄位。
        if let Some(pos) = line.find("package=") {
            let tail = &line[pos + "package=".len()..];
            current = Some(
                tail.chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_')
                    .collect(),
            );
        } else if let Some(head) = trimmed.split(':').next() {
            // 2. 形如 `com.example.player:` 的區塊標頭。
            if head.contains('.') && !head.contains(' ') && packages.contains_key(head) {
                current = Some(head.to_string());
            }
        }

        let playing = line.contains("state=3")
            || line.contains("state=PlaybackState {state=3")
            || line.contains("state:playing");
        if !playing {
            continue;
        }
        if let Some(name) = &current {
            if let Some(uid) = packages.get(name) {
                out.push(*uid);
            }
        }
    }
    Some(out)
}

/// `dumpsys telephony.registry`：`mCallState` 非 0 → 通話中（全域，對所有候選 App 生效）。
///
/// 回傳「所有 uid」是不合理的；這裡用 `u32::MAX` 當哨兵，由過濾器視為全域豁免。
pub const GLOBAL_CALL_UID: u32 = u32::MAX;

pub fn parse_telephony(text: &str) -> Option<Vec<u32>> {
    if !text.contains("mCallState") && !text.contains("CallState") {
        return None;
    }
    let in_call = text.lines().any(|line| {
        if let Some(pos) = line.find("mCallState=") {
            return !line[pos + "mCallState=".len()..].starts_with('0');
        }
        if let Some(pos) = line.find("mCallState:") {
            return !line[pos + "mCallState:".len()..]
                .trim_start()
                .starts_with('0');
        }
        false
    });
    Some(if in_call {
        vec![GLOBAL_CALL_UID]
    } else {
        vec![]
    })
}

/// `dumpsys power`：`Wake Locks: size=` 之後的區塊，抓 `PARTIAL_WAKE_LOCK` 行裡的套件名。
pub fn parse_wakelocks(text: &str, packages: &HashMap<String, u32>) -> Option<Vec<u32>> {
    if !text.contains("Wake Locks") {
        return None;
    }
    let mut in_section = false;
    let mut out = Vec::new();
    for line in text.lines() {
        if line.contains("Wake Locks") {
            in_section = true;
            continue;
        }
        if !in_section {
            continue;
        }
        // 區塊到下一個非縮排行為止。
        if !line.starts_with(' ') && !line.starts_with('\t') && !line.trim().is_empty() {
            break;
        }
        if !line.contains("WAKE_LOCK") {
            continue;
        }
        // 套件名可能出現在行內任何位置（`... com.foo.bar` 或 `tag=com.foo`）。
        for token in line.split(|c: char| {
            c.is_whitespace() || c == ':' || c == '=' || c == ',' || c == '{' || c == '"'
        }) {
            if token.contains('.') {
                if let Some(uid) = packages.get(token) {
                    out.push(*uid);
                }
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::shell::{FakeRule, FakeShell};

    fn packages() -> HashMap<String, u32> {
        let mut map = HashMap::new();
        map.insert("com.example.player".to_string(), 10234);
        map.insert("com.example.caller".to_string(), 10235);
        map
    }

    #[test]
    fn parses_audio_started_lines() {
        let text = "\
PlaybackActivityMonitor:
  piid:5 uid:10234 state:started type:android.media.AudioTrack
  piid:6 uid:10235 state:paused type:android.media.AudioTrack
";
        assert_eq!(parse_audio(text), Some(vec![10234]));
        // 沒有任何 uid／PlaybackActivity → 無法解析。
        assert_eq!(parse_audio("garbage"), None);
        // 有格式但沒有播放 → 空集合（合法的「沒在播」）。
        assert_eq!(parse_audio("uid:10234 state:paused"), Some(vec![]));
    }

    #[test]
    fn parses_media_session_by_package() {
        let text = "\
MediaSessionService:
  com.example.player: Session... state=PlaybackState {state=3, position=1200}
  com.other: state=PlaybackState {state=2}
";
        assert_eq!(parse_media_session(text, &packages()), Some(vec![10234]));
        assert_eq!(parse_media_session("nothing here", &packages()), None);
    }

    #[test]
    fn parses_call_state() {
        let in_call = "mCallState=2\n";
        assert_eq!(parse_telephony(in_call), Some(vec![GLOBAL_CALL_UID]));
        let idle = "mCallState=0\n";
        assert_eq!(parse_telephony(idle), Some(vec![]));
        assert_eq!(parse_telephony("no telephony"), None);
    }

    #[test]
    fn parses_wakelocks() {
        let text = "\
Power Manager State:
  Wake Locks: size=1
    PARTIAL_WAKE_LOCK 'AudioMix' ACQ=-1s com.example.player
  Other state:
";
        assert_eq!(parse_wakelocks(text, &packages()), Some(vec![10234]));
        assert_eq!(parse_wakelocks("nothing", &packages()), None);
        // 沒有持有者 → 空集合。
        let none = "Wake Locks: size=0\n";
        assert_eq!(parse_wakelocks(none, &packages()), Some(vec![]));
    }

    fn fake(rules: Vec<FakeRule>) -> FakeShell {
        FakeShell::new(rules)
    }

    #[test]
    fn collector_marks_unavailable_on_failure() {
        let shell = fake(vec![
            FakeShell::ok(
                "/system/bin/dumpsys",
                &["audio"],
                "piid:5 uid:10234 state:started\n",
            ),
            FakeShell::fail("/system/bin/dumpsys", &["media_session"], 1, "denied"),
        ]);
        let mut collector = L5Collector::new(&shell, CollectorConfig::default());
        let result = collector.collect(1_000, &packages());
        // 兩個來源都被執行（預設每輪 2 個），其中一個失敗 → 快照不可用。
        assert!(!result.snapshot.available, "有來源失敗就必須 fail-closed");
        assert_eq!(result.commands_run, 2);
        assert_eq!(collector.next_allowed_ms, 3_000, "必須遵守限速");
        assert!(!collector.due(2_000));
        assert!(collector.due(3_000));
    }

    #[test]
    fn collector_disables_source_after_repeated_failures() {
        let shell = fake(vec![
            FakeShell::fail("/system/bin/dumpsys", &["audio"], 1, "denied"),
            FakeShell::ok("/system/bin/dumpsys", &["media_session"], "no sessions\n"),
        ]);
        let cfg = CollectorConfig {
            max_commands_per_cycle: 4,
            max_failures: 2,
            ..Default::default()
        };
        let mut collector = L5Collector::new(&shell, cfg);
        // 每輪把 4 個來源都跑一次，audio 每輪都失敗。
        let r1 = collector.collect(0, &packages());
        assert!(!r1.snapshot.available);
        let r2 = collector.collect(2_000, &packages());
        assert!(!r2.snapshot.available);
        assert!(r2.issues.iter().any(|i| i.code == IssueCode::L5Unavailable));
        assert!(collector.disabled_sources().contains(&"audio"));
    }

    #[test]
    fn successful_cycle_reports_facts() {
        let shell = fake(vec![
            FakeShell::ok(
                "/system/bin/dumpsys",
                &["audio"],
                "piid:5 uid:10234 state:started\n",
            ),
            FakeShell::ok(
                "/system/bin/dumpsys",
                &["media_session"],
                "MediaSessionService:\n",
            ),
        ]);
        let mut collector = L5Collector::new(&shell, CollectorConfig::default());
        let result = collector.collect(0, &packages());
        assert!(result.snapshot.available);
        assert_eq!(result.snapshot.facts.len(), 1);
        assert_eq!(result.snapshot.facts[0].0, 10234);
        assert_eq!(result.snapshot.facts[0].1, ExemptReason::AudioActive);
    }

    #[test]
    fn output_size_limit_marks_unavailable() {
        let shell = fake(vec![FakeShell::ok(
            "/system/bin/dumpsys",
            &["audio"],
            &"x".repeat(2048),
        )]);
        let cfg = CollectorConfig {
            max_output_bytes: 1024,
            max_commands_per_cycle: 1,
            ..Default::default()
        };
        let mut collector = L5Collector::new(&shell, cfg);
        let result = collector.collect(0, &packages());
        assert!(!result.snapshot.available);
        assert!(result.issues.is_empty(), "未達失敗上限前不產生 issue");
    }
}
