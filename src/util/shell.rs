//! 受控子進程執行（**全模組唯一**允許 spawn 外部程式的地方）。
//!
//! 契約要求（I9／§9.9）：輪詢迴圈內不得 spawn；只有 L5 collector、`probe`、
//! 決策時刻的 `cmd`／`getprop` 可以，且一律：
//! 1. 絕對路徑、參數陣列、**絕不經過 shell**（不拼字串、不 `sh -c`）。
//! 2. stdout／stderr 導向**暫存檔**而不是 pipe：`dumpsys` 這類程式輸出可達數 MB，
//!    pipe 緩衝區（64KB）滿了會讓子進程阻塞、父進程在 `wait` 上等死（舊作踩過）。
//! 3. 硬性逾時，逾時即 `SIGKILL` 並標記 `timed_out`。
//! 4. 讀回時有上限，超出即截斷並標記 `truncated`（避免 OOM）。
//!
//! 測試用 [`FakeShell`] 注入固定輸出，因此上層（pkg／rootmgr）不需要真的執行
//! `pm`／`magisk` 也能在電腦上驗證解析邏輯。

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::error::{AppError, ErrorCode, Result};

/// 單一輸出流的讀取上限（stdout 與 stderr 各自計算）。
pub const MAX_CAPTURE_BYTES: u64 = 2 * 1024 * 1024;

/// 子進程執行結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// 正常結束且退出碼為 0。
    pub ok: bool,
    /// 退出碼（被訊號殺掉時為 `None`）。
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// 是否逾時被我們殺掉。
    pub timed_out: bool,
    /// 是否因為超過 [`MAX_CAPTURE_BYTES`] 而被截斷。
    pub truncated: bool,
    pub elapsed_ms: u64,
}

impl CommandOutput {
    /// 方便測試／mock 建立輸出。
    pub fn success(stdout: impl Into<String>) -> Self {
        CommandOutput {
            ok: true,
            code: Some(0),
            stdout: stdout.into(),
            stderr: String::new(),
            timed_out: false,
            truncated: false,
            elapsed_ms: 0,
        }
    }

    /// 建立失敗輸出（非零退出碼）。
    pub fn failure(code: i32, stdout: impl Into<String>, stderr: impl Into<String>) -> Self {
        CommandOutput {
            ok: false,
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
            timed_out: false,
            truncated: false,
            elapsed_ms: 0,
        }
    }

    /// 建立逾時輸出。
    pub fn timeout() -> Self {
        CommandOutput {
            ok: false,
            code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
            truncated: false,
            elapsed_ms: 0,
        }
    }

    /// 取 stdout 的第一行（錯誤訊息用）。
    pub fn first_line(&self) -> &str {
        let line = self.stdout.lines().next().unwrap_or("").trim();
        if line.is_empty() {
            self.stderr.lines().next().unwrap_or("").trim()
        } else {
            line
        }
    }
}

/// 可注入的子進程執行器。
pub trait Shell: Send + Sync {
    /// 執行 `prog`（必須是絕對路徑）並在 `timeout_ms` 後強制結束。
    ///
    /// 回傳 `Ok` 只代表「跑完了」，退出碼要看 [`CommandOutput::ok`]。
    fn run(&self, prog: &str, args: &[&str], timeout_ms: u64) -> Result<CommandOutput>;
}

/// 程式路徑是否可安全執行：絕對路徑、不含空白與 shell 元字元。
pub fn is_safe_program_path(prog: &str) -> bool {
    if !prog.starts_with('/') || prog.len() > 256 {
        return false;
    }
    !prog.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                ';' | '|' | '&' | '$' | '`' | '<' | '>' | '(' | ')' | '\'' | '"' | '\\'
            )
    })
}

/// 全域序號：同一進程內多個 `RealShell` 共用，避免暫存檔名撞車
/// （測試平行執行時真的撞過 `EEXIST`）。
static SHELL_SEQ: AtomicU64 = AtomicU64::new(0);

/// 真實執行器。
pub struct RealShell {
    tmp_dir: PathBuf,
}

impl RealShell {
    /// `tmp_dir` 必須存在且可寫（daemon 用 `run/`）。
    pub fn new(tmp_dir: impl Into<PathBuf>) -> Self {
        RealShell {
            tmp_dir: tmp_dir.into(),
        }
    }

    fn temp_path(&self, tag: &str) -> PathBuf {
        let n = SHELL_SEQ.fetch_add(1, Ordering::Relaxed);
        self.tmp_dir.join(format!(
            ".cmd.{}.{}.{}.{}.tmp",
            std::process::id(),
            n,
            crate::util::mono_ms(),
            tag
        ))
    }

    /// 讀取暫存檔（上限 [`MAX_CAPTURE_BYTES`]）；回傳 `(內容, 是否截斷)`。
    fn read_capped(path: &Path) -> (String, bool) {
        let mut buf = Vec::new();
        let truncated = match fs::File::open(path) {
            Ok(file) => {
                let mut limited = file.take(MAX_CAPTURE_BYTES + 1);
                let _ = limited.read_to_end(&mut buf);
                buf.len() as u64 > MAX_CAPTURE_BYTES
            }
            Err(_) => return (String::new(), false),
        };
        if truncated {
            buf.truncate(MAX_CAPTURE_BYTES as usize);
        }
        (String::from_utf8_lossy(&buf).into_owned(), truncated)
    }
}

impl Shell for RealShell {
    fn run(&self, prog: &str, args: &[&str], timeout_ms: u64) -> Result<CommandOutput> {
        if !is_safe_program_path(prog) {
            return Err(AppError::new(
                ErrorCode::EUsage,
                format!("拒絕執行非絕對／含不安全字元的程式路徑：{prog}"),
            )
            .with_detail("program", serde_json::json!(prog)));
        }
        let out_path = self.temp_path("out");
        let err_path = self.temp_path("err");
        // 用 create_new 避免任何形式的覆寫；暫存檔權限 0600。
        let out_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode_0600()
            .open(&out_path)
            .map_err(|e| AppError::io(ErrorCode::EIo, "create", &out_path, &e))?;
        let err_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode_0600()
            .open(&err_path)
            .map_err(|e| {
                let _ = fs::remove_file(&out_path);
                AppError::io(ErrorCode::EIo, "create", &err_path, &e)
            })?;

        let started = Instant::now();
        let spawned = Command::new(prog)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_file))
            .stderr(Stdio::from(err_file))
            .spawn();

        let mut child = match spawned {
            Ok(child) => child,
            Err(err) => {
                let _ = fs::remove_file(&out_path);
                let _ = fs::remove_file(&err_path);
                // ENOENT 對呼叫端是「這個 binary 不存在，換下一個候選路徑」。
                // 用 raw_os_error 判斷而不是 `kind()`：後者在部分平台／包裝下
                // 會回 `Uncategorized`，讓「換下一個候選路徑」的邏輯失效。
                let code = if err.raw_os_error() == Some(libc::ENOENT)
                    || err.kind() == ErrorKind::NotFound
                {
                    ErrorCode::ENotFound
                } else {
                    ErrorCode::EIo
                };
                return Err(AppError::io(code, "spawn", Path::new(prog), &err)
                    .with_detail("program", serde_json::json!(prog)));
            }
        };

        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if started.elapsed().as_millis() as u64 >= timeout_ms {
                        // SIGKILL：`term` 對頑固的 dumpsys 不一定有效。
                        let _ = child.kill();
                        let _ = child.wait();
                        timed_out = true;
                        break None;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = fs::remove_file(&out_path);
                    let _ = fs::remove_file(&err_path);
                    return Err(AppError::io(ErrorCode::EIo, "wait", Path::new(prog), &err));
                }
            }
        };

        let (stdout, out_truncated) = Self::read_capped(&out_path);
        let (stderr, err_truncated) = Self::read_capped(&err_path);
        let _ = fs::remove_file(&out_path);
        let _ = fs::remove_file(&err_path);

        Ok(CommandOutput {
            ok: !timed_out && matches!(status, Some(ref s) if s.success()),
            code: status.and_then(|s| s.code()),
            stdout,
            stderr,
            timed_out,
            truncated: out_truncated || err_truncated,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }
}

/// 設定權限 0600 的小輔助（避免到處 import OpenOptionsExt）。
trait Mode0600 {
    fn mode_0600(&mut self) -> &mut Self;
}

impl Mode0600 for OpenOptions {
    fn mode_0600(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.mode(0o600)
    }
}

/// 測試／離線用：依序回放預先準備好的輸出。
pub struct FakeShell {
    rules: Mutex<Vec<FakeRule>>,
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

/// 一條回放規則：`prog` 相同且 `args` 是實際參數的前綴即命中。
#[derive(Debug, Clone)]
pub struct FakeRule {
    pub prog: String,
    pub args: Vec<String>,
    pub output: std::result::Result<CommandOutput, (ErrorCode, String)>,
}

impl FakeShell {
    pub fn new(rules: Vec<FakeRule>) -> Self {
        FakeShell {
            rules: Mutex::new(rules),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// 建立一條「成功輸出」規則。
    pub fn ok(prog: &str, args: &[&str], stdout: &str) -> FakeRule {
        FakeRule {
            prog: prog.to_string(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            output: Ok(CommandOutput::success(stdout)),
        }
    }

    /// 建立一條「執行失敗（Err）」規則，例如程式不存在。
    pub fn missing(prog: &str, args: &[&str]) -> FakeRule {
        FakeRule {
            prog: prog.to_string(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            output: Err((ErrorCode::ENotFound, format!("{prog}: not found"))),
        }
    }

    /// 建立一條「跑完但退出碼非 0」規則。
    pub fn fail(prog: &str, args: &[&str], code: i32, stderr: &str) -> FakeRule {
        FakeRule {
            prog: prog.to_string(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            output: Ok(CommandOutput::failure(code, "", stderr)),
        }
    }

    /// 已發生的呼叫（測試斷言用）。
    pub fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }
}

impl Shell for FakeShell {
    fn run(&self, prog: &str, args: &[&str], _timeout_ms: u64) -> Result<CommandOutput> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push((
                prog.to_string(),
                args.iter().map(|s| (*s).to_string()).collect(),
            ));
        }
        let mut rules = self
            .rules
            .lock()
            .map_err(|_| AppError::new(ErrorCode::EInternal, "FakeShell 規則鎖中毒"))?;
        let idx = rules.iter().position(|rule| {
            rule.prog == prog
                && args.starts_with(&rule.args.iter().map(String::as_str).collect::<Vec<_>>())
        });
        let Some(idx) = idx else {
            return Err(AppError::new(
                ErrorCode::EInternal,
                format!("FakeShell 沒有對應規則：{prog} {:?}", args),
            ));
        };
        let rule = rules.remove(idx);
        match rule.output {
            Ok(output) => Ok(output),
            Err((code, message)) => Err(AppError::new(code, message)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> RealShell {
        RealShell::new(std::env::temp_dir())
    }

    #[test]
    fn rejects_unsafe_program_paths() {
        assert!(is_safe_program_path("/system/bin/pm"));
        assert!(!is_safe_program_path("pm"));
        assert!(!is_safe_program_path("/system/bin/pm; rm -rf /"));
        assert!(!is_safe_program_path("/system/bin/pm && id"));
        assert!(!is_safe_program_path("/system/bin/$(id)"));
        assert!(!is_safe_program_path("/system/bin/pm\n"));
        assert!(!is_safe_program_path(""));

        let s = shell();
        let err = s.run("pm", &["list"], 100).expect_err("相對路徑必須被拒");
        assert_eq!(err.code, ErrorCode::EUsage);
        let err = s
            .run("/bin/echo; id", &["x"], 100)
            .expect_err("注入必須被拒");
        assert_eq!(err.code, ErrorCode::EUsage);
    }

    #[test]
    fn captures_stdout_and_exit_code() {
        let s = shell();
        let out = s.run("/bin/echo", &["hello"], 5_000).expect("執行");
        assert!(out.ok);
        assert_eq!(out.code, Some(0));
        assert_eq!(out.stdout.trim(), "hello");
        assert!(!out.timed_out);
        assert!(!out.truncated);
        assert_eq!(out.first_line(), "hello");

        let out = s.run("/bin/sh", &["-c", "exit 3"], 5_000).expect("執行");
        assert!(!out.ok, "非零退出碼必須 ok=false");
        assert_eq!(out.code, Some(3));
    }

    #[test]
    fn timeout_kills_child() {
        let s = shell();
        let out = s.run("/bin/sleep", &["10"], 120).expect("執行");
        assert!(!out.ok);
        assert!(out.timed_out, "應標記逾時");
        assert!(
            out.elapsed_ms < 3_000,
            "逾時後應立即返回，實際 {}ms",
            out.elapsed_ms
        );
    }

    #[test]
    fn missing_program_reports_not_found() {
        let s = shell();
        let err = s
            .run("/nonexistent/program", &[], 1_000)
            .expect_err("應失敗");
        assert_eq!(
            err.code,
            ErrorCode::ENotFound,
            "呼叫端要能靠這個碼換候選路徑"
        );
    }

    #[test]
    fn temp_files_are_cleaned_up() {
        let dir = std::env::temp_dir().join(format!("itomb_shell_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("建立目錄");
        let s = RealShell::new(&dir);
        assert!(s.run("/bin/echo", &["x"], 5_000).is_ok());
        let leftovers: Vec<String> = fs::read_dir(&dir)
            .expect("readdir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(leftovers.is_empty(), "暫存檔未清理：{leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fake_shell_replays_and_records() {
        let fake = FakeShell::new(vec![
            FakeShell::ok("/system/bin/cmd", &["package", "list"], "package:com.a\n"),
            FakeShell::fail("/system/bin/pm", &["uninstall"], 1, "Failure"),
            FakeShell::missing("/data/adb/magisk/magisk64", &["--sqlite"]),
        ]);

        let out = fake
            .run("/system/bin/cmd", &["package", "list", "packages"], 10)
            .expect("規則命中");
        assert_eq!(out.stdout, "package:com.a\n");

        let out = fake
            .run("/system/bin/pm", &["uninstall", "--user", "0"], 10)
            .expect("規則命中");
        assert!(!out.ok);
        assert_eq!(out.code, Some(1));

        let err = fake
            .run("/data/adb/magisk/magisk64", &["--sqlite", "x"], 10)
            .expect_err("規則命中");
        assert_eq!(err.code, ErrorCode::ENotFound);

        // 規則用完 → 明確錯誤（不是靜默成功）。
        let err = fake
            .run("/system/bin/cmd", &["package"], 10)
            .expect_err("規則已用完");
        assert_eq!(err.code, ErrorCode::EInternal);

        assert_eq!(fake.calls().len(), 4);
        assert_eq!(fake.calls()[0].0, "/system/bin/cmd");
    }
}
