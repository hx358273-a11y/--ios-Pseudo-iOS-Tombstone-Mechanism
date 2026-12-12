//! 通用工具：純函式、位元組小工具、時間與時鐘抽象。
//!
//! 這裡只放**無 I/O**（或只有單一 syscall）的東西，讓純邏輯可以在電腦上
//! `cargo test`。真正的檔案操作在 [`fs`]，且全部經由 `Result` 回報。
//!
//! 注意：契約原本規劃 `util/{fs,json,time}.rs` 三個檔；實作時 `time.rs` 只會
//! 有兩個函式與一個 trait，因此合併進本檔（契約決策 D29），`json.rs` 保留給
//! 設定檔載入/落盤的輔助函式。

pub mod fs;
pub mod json;
pub mod shell;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 目前時間（epoch 毫秒）。契約鐵律：所有時間戳都是毫秒整數。
pub fn now_ms() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as u64,
        // 系統時鐘被調到 1970 之前（極少見，但測試環境可能）→ 0，不 panic。
        Err(_) => 0,
    }
}

/// 單調時間（毫秒，`CLOCK_MONOTONIC`）。用於量測延遲與退避，不受系統改時間影響。
pub fn mono_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime 只會寫入我們提供的 timespec；CLOCK_MONOTONIC 是
    // 合法時鐘 id。回傳值我們有檢查，失敗時回 0 而不是使用未初始化的值。
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if rc != 0 || ts.tv_sec < 0 || ts.tv_nsec < 0 {
        return 0;
    }
    (ts.tv_sec as u64)
        .saturating_mul(1000)
        .saturating_add((ts.tv_nsec as u64) / 1_000_000)
}

/// 自 `since` 起經過的毫秒數（`Instant` 版本，供短區間量測）。
pub fn elapsed_ms(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

/// 週期性 tick 的「下一次到期時間」計算，避免累積漂移。
///
/// 回傳 `next`（下次到期）與建議的 `wait_ms`（可用於 `poll()` 逾時）。
pub fn schedule_next(period_ms: u64, last_ms: u64, now: u64) -> (u64, u64) {
    let period = period_ms.max(1);
    let due = last_ms.saturating_add(period);
    if due <= now {
        // 已經遲到：以下一個週期為基準，避免一次補跑造成尖峰。
        (now.saturating_add(period), 0)
    } else {
        (due, due - now)
    }
}

/// 夾在 `[lo, hi]` 內；若 `lo > hi` 則回 `lo`。
pub fn clamp_u64(v: u64, lo: u64, hi: u64) -> u64 {
    if lo > hi {
        return lo;
    }
    v.clamp(lo, hi)
}

/// 夾在 `[lo, hi]` 內；若 `lo > hi` 則回 `lo`。
pub fn clamp_u32(v: u32, lo: u32, hi: u32) -> u32 {
    if lo > hi {
        return lo;
    }
    v.clamp(lo, hi)
}

/// Android 套件名驗證（比單純正則更嚴格，來源：舊作 RootGuard 的實機經驗）。
///
/// 規則：長度 1..=255；至少兩段以 `.` 分隔；每段非空；第一段首字必須是英文字母；
/// 其餘字元只允許 `[A-Za-z0-9_]`。這能擋掉 `..`、`.foo`、`foo.`、含 `/` 或空白
/// 的惡意輸入，避免它們被拼進命令字串或日誌。
pub fn valid_package(s: &str) -> bool {
    if s.is_empty() || s.len() > 255 {
        return false;
    }
    let mut segments = 0usize;
    for (idx, seg) in s.split('.').enumerate() {
        let mut chars = seg.chars();
        match chars.next() {
            Some(c) if c.is_ascii_alphabetic() => {}
            // Android 允許非首段以數字或底線開頭（例如 com.example.1password）。
            Some(c) if idx > 0 && (c.is_ascii_digit() || c == '_') => {}
            _ => return false,
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

/// uid 是否落在「使用者 App」的合法範圍（10000..=199999，含多用戶）。
pub fn valid_app_uid(uid: u32) -> bool {
    (10_000..=199_999).contains(&uid)
}

/// 小端 `u32` 讀取；越界回 `None`（不 panic）。
pub fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// 小端 `i32` 讀取；越界回 `None`。
pub fn read_i32_le(data: &[u8], off: usize) -> Option<i32> {
    read_u32_le(data, off).map(|v| v as i32)
}

/// 小端 `u64` 讀取；越界回 `None`。
pub fn read_u64_le(data: &[u8], off: usize) -> Option<u64> {
    let b = data.get(off..off.checked_add(8)?)?;
    let mut buf = [0u8; 8];
    buf.copy_from_slice(b);
    Some(u64::from_le_bytes(buf))
}

/// 以小端 `u32` 讀取並去除尾端 NUL 的字串（用於 KernelSU allowlist 的 `key[256]`）。
///
/// 非 UTF-8 位元組以 `U+FFFD` 取代（`from_utf8_lossy`），不 panic、不回 `None`：
/// 解析失敗由呼叫端用 [`valid_package`] 再篩一次。
pub fn read_cstr_lossy(data: &[u8], off: usize, max: usize) -> Option<String> {
    let end = off.checked_add(max)?.min(data.len());
    let slice = data.get(off..end)?;
    let nul = slice.iter().position(|b| *b == 0).unwrap_or(slice.len());
    Some(String::from_utf8_lossy(&slice[..nul]).into_owned())
}

/// 解析 `true/false`、`1/0`、`on/off`、`yes/no`（設定檔與 CLI 共用）。
pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Some(true),
        "false" | "0" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// 解析十進位 `u64`，拒絕空白與負號。
pub fn parse_u64(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse::<u64>().ok()
}

/// POSIX 單引號跳脫：`abc` → `'abc'`，`a'b` → `'a'\''b'`。
///
/// 前端與 `framework_assist` 的 `settings`／`device_config` 呼叫共用此函式；
/// 但**套件名已先用 [`valid_package`] 驗過**，跳脫只是第二道防線。
pub fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// 可注入的時鐘。daemon 的 FSM／退避／寬限期全部吃這個 trait，
/// 單元測試用 [`FixedClock`] 就能精確控制時間（契約 §4.1 的可測試性要求）。
pub trait Clock: Send + Sync + 'static {
    fn now_ms(&self) -> u64;
}

/// 系統時鐘（生產環境使用）。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        now_ms()
    }
}

/// 測試用可調時鐘：建構時給定初始毫秒，之後用 [`FixedClock::advance`] 推進。
#[derive(Debug)]
pub struct FixedClock {
    ms: AtomicU64,
}

impl FixedClock {
    pub fn new(start_ms: u64) -> Self {
        FixedClock {
            ms: AtomicU64::new(start_ms),
        }
    }

    /// 設定絕對時間（測試中模擬「使用者改了系統時間」）。
    pub fn set(&self, ms: u64) {
        self.ms.store(ms, Ordering::SeqCst);
    }

    /// 前進 `delta_ms`。
    pub fn advance(&self, delta_ms: u64) {
        self.ms.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.ms.load(Ordering::SeqCst)
    }
}

/// 讓 `Arc<dyn Clock>`／`Arc<FixedClock>` 也能直接當 `Clock` 使用。
impl<T: Clock + ?Sized> Clock for std::sync::Arc<T> {
    fn now_ms(&self) -> u64 {
        (**self).now_ms()
    }
}

/// 建立唯一的測試目錄（平行測試不會撞名）。
#[cfg(test)]
pub fn scratch_dir(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "itomb_{tag}_{}_{}_{seq}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_validation_is_strict() {
        for good in [
            "com.example.app",
            "jp.naver.line.android",
            "a.b",
            "com.example.1password",
            "com.example._x",
            "me.yuki.folk",
        ] {
            assert!(valid_package(good), "應接受：{good}");
        }
        for bad in [
            "",
            "foo",
            ".foo",
            "foo.",
            "com..app",
            "com.example/app",
            "com.example app",
            "com.exa-mple.app",
            "1com.example.app",
            "com.例子.app",
        ] {
            assert!(!valid_package(bad), "應拒絕：{bad:?}");
        }
        // 長度上限 255
        let long = format!("com.{}", "a".repeat(251));
        assert_eq!(long.len(), 255);
        assert!(valid_package(&long));
        let too_long = format!("com.{}", "a".repeat(252));
        assert!(!valid_package(&too_long));
    }

    #[test]
    fn uid_range_helper() {
        assert!(!valid_app_uid(0));
        assert!(!valid_app_uid(1_000));
        assert!(!valid_app_uid(9_999));
        assert!(valid_app_uid(10_000));
        assert!(valid_app_uid(101_234));
        assert!(valid_app_uid(199_999));
        assert!(!valid_app_uid(200_000));
    }

    #[test]
    fn le_readers_do_not_panic_on_short_input() {
        let d = [1u8, 0, 0, 0, 2, 0, 0, 0];
        assert_eq!(read_u32_le(&d, 0), Some(1));
        assert_eq!(read_u32_le(&d, 4), Some(2));
        assert_eq!(read_u32_le(&d, 6), None);
        assert_eq!(read_u32_le(&d, usize::MAX), None);
        assert_eq!(read_i32_le(&d, 0), Some(1));
        assert_eq!(read_u64_le(&d, 0), Some(0x0000_0002_0000_0001));
        assert_eq!(read_u64_le(&d, 1), None);
    }

    #[test]
    fn cstr_reader_stops_at_nul_and_handles_garbage() {
        let mut d = vec![0u8; 8];
        d[0..4].copy_from_slice(b"abc\0");
        assert_eq!(read_cstr_lossy(&d, 0, 8).as_deref(), Some("abc"));
        // 沒有 NUL：取到上限。
        let raw = b"com.example.app";
        assert_eq!(read_cstr_lossy(raw, 0, 5).as_deref(), Some("com.e"));
        // 越界。
        assert_eq!(read_cstr_lossy(raw, 100, 4), None);
        // 非 UTF-8 不 panic。
        let junk = [0xffu8, 0xfe, 0];
        assert!(read_cstr_lossy(&junk, 0, 3).is_some());
    }

    #[test]
    fn bool_and_u64_parsing() {
        for (s, v) in [("true", true), ("1", true), ("ON", true), ("yes", true)] {
            assert_eq!(parse_bool(s), Some(v), "{s}");
        }
        for (s, v) in [
            ("false", false),
            ("0", false),
            ("Off", false),
            ("no", false),
        ] {
            assert_eq!(parse_bool(s), Some(v), "{s}");
        }
        assert_eq!(parse_bool("maybe"), None);
        assert_eq!(parse_bool(""), None);

        assert_eq!(parse_u64("42"), Some(42));
        assert_eq!(parse_u64(" 42 "), Some(42));
        assert_eq!(parse_u64(""), None);
        assert_eq!(parse_u64("-1"), None);
        assert_eq!(parse_u64("4 2"), None);
        assert_eq!(parse_u64("4.2"), None);
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("abc"), "'abc'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(shell_quote(""), "''");
        // 典型注入嘗試：每個單引號都被改寫成 '\'' ，因此無法逃出引號。
        let q = shell_quote("x'; rm -rf /; '");
        assert_eq!(q, "'x'\\''; rm -rf /; '\\'''");
        assert!(q.starts_with('\'') && q.ends_with('\''));
        // 引號總數必為偶數（單引號成對出現）。
        assert_eq!(q.matches('\'').count() % 2, 0);
    }

    #[test]
    fn clamp_and_schedule() {
        assert_eq!(clamp_u64(5, 10, 20), 10);
        assert_eq!(clamp_u64(25, 10, 20), 20);
        assert_eq!(clamp_u64(15, 10, 20), 15);
        assert_eq!(clamp_u64(5, 20, 10), 20);
        assert_eq!(clamp_u32(0, 1, 3), 1);

        assert_eq!(schedule_next(1000, 0, 0), (1000, 1000));
        assert_eq!(schedule_next(1000, 0, 400), (1000, 600));
        // 遲到：以現在為基準重排，wait=0。
        assert_eq!(schedule_next(1000, 0, 5000), (6000, 0));
        assert_eq!(schedule_next(0, 0, 0), (1, 1));
    }

    #[test]
    fn fixed_clock_advances() {
        let c = FixedClock::new(100);
        assert_eq!(c.now_ms(), 100);
        c.advance(50);
        assert_eq!(c.now_ms(), 150);
        c.set(7);
        assert_eq!(c.now_ms(), 7);
        // 透過 trait object 也能用（daemon 就是這樣注入的）。
        let boxed: Box<dyn Clock> = Box::new(FixedClock::new(9));
        assert_eq!(boxed.now_ms(), 9);
    }

    #[test]
    fn wall_clock_and_monotonic_are_sane() {
        assert!(now_ms() > 1_600_000_000_000, "now_ms 應為 2020 年後的毫秒");
        let m1 = mono_ms();
        let m2 = mono_ms();
        assert!(m2 >= m1);
        let start = Instant::now();
        assert!(elapsed_ms(start) < 10_000);
    }
}
