//! 看門狗（契約 五-7、D6）。
//!
//! 主迴圈是單執行緒的（D41），一旦卡住（例如某個 syscall 卡死），就沒有任何人能
//! 把凍結中的 App 解開。看門狗用**另一條執行緒**做兩件事：
//!
//! 1. 寫 `state/safe_mode`（下次啟動會進安全模式，UI 看得到）。
//! 2. 對自己送 `SIGTERM`；若 2 秒後還活著就送 `SIGKILL` → **guardian 的管道 EOF
//!    會接手全數解凍**（這是比「在主迴圈裡解凍」更可靠的保證）。
//!
//! 心跳用 `CLOCK_MONOTONIC`（不受使用者改時間影響）。判定本身是純函式，
//! 觸發動作可以注入，因此測試不需要真的殺掉自己。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::state::{SafeModeMarker, SafeModeReason};

/// 看門狗設定。
#[derive(Debug, Clone, Copy)]
pub struct WatchdogConfig {
    /// 多久沒有心跳就視為卡死。
    pub timeout_ms: u64,
    /// 送 `SIGTERM` 後等多久才 `SIGKILL`。
    pub grace_ms: u64,
    /// 檢查間隔。
    pub poll_ms: u64,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        WatchdogConfig {
            timeout_ms: 10_000,
            grace_ms: 2_000,
            poll_ms: 500,
        }
    }
}

/// 心跳是否過期（純函式）。
pub fn is_stalled(now_ms: u64, heartbeat_ms: u64, timeout_ms: u64) -> bool {
    now_ms.saturating_sub(heartbeat_ms) >= timeout_ms
}

/// 看門狗控制代。
pub struct WatchdogHandle {
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl WatchdogHandle {
    /// 停止看門狗（正常關閉時呼叫，避免它把正在收尾的 daemon 殺掉）。
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for WatchdogHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// 啟動看門狗（生產版本：真的送訊號）。
pub fn spawn(
    heartbeat: Arc<AtomicU64>,
    config: WatchdogConfig,
    marker: SafeModeMarker,
) -> WatchdogHandle {
    let killer = Arc::new(|pid: i32| {
        // SAFETY: kill 只影響指定 pid（這裡是自己）。
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        std::thread::sleep(Duration::from_millis(2_000));
        // SAFETY: 同上；仍然活著就強殺，交給 guardian 收尾。
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    });
    spawn_with(heartbeat, config, marker, killer)
}

/// 可注入殺手版本的看門狗（測試用）。
pub fn spawn_with(
    heartbeat: Arc<AtomicU64>,
    config: WatchdogConfig,
    marker: SafeModeMarker,
    killer: Arc<dyn Fn(i32) + Send + Sync>,
) -> WatchdogHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let join = std::thread::spawn(move || {
        while !stop_flag.load(Ordering::SeqCst) {
            let now = crate::util::mono_ms();
            let last = heartbeat.load(Ordering::SeqCst);
            if is_stalled(now, last, config.timeout_ms) {
                // 1. 先留下標記（下次啟動進安全模式）。
                let _ = marker.write(SafeModeReason::Watchdog);
                crate::log::error(
                    "watchdog",
                    &format!(
                        "主迴圈 {}ms 沒有心跳（門檻 {}ms），觸發全數解凍流程",
                        now.saturating_sub(last),
                        config.timeout_ms
                    ),
                );
                // 2. 送訊號；guardian 會接手解凍。
                killer(std::process::id() as i32);
                return;
            }
            std::thread::sleep(Duration::from_millis(config.poll_ms.max(10)));
        }
    });
    WatchdogHandle {
        stop,
        join: Some(join),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn stall_boundary() {
        assert!(!is_stalled(1_000, 900, 200));
        assert!(is_stalled(1_100, 900, 200));
        assert!(is_stalled(5_000, 900, 200));
        // 心跳在「未來」（時間倒退）不算卡死。
        assert!(!is_stalled(1_000, 2_000, 200));
    }

    #[test]
    fn triggers_marker_and_killer() {
        let dir = crate::util::scratch_dir("watchdog");
        let marker = SafeModeMarker::new(dir.join("safe_mode"));
        let heartbeat = Arc::new(AtomicU64::new(0));
        // 心跳停在 0（mono_ms 遠大於門檻）→ 立刻觸發。
        let calls: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = calls.clone();
        let killer: Arc<dyn Fn(i32) + Send + Sync> = Arc::new(move |pid| {
            if let Ok(mut list) = recorder.lock() {
                list.push(pid);
            }
        });
        let handle = spawn_with(
            heartbeat,
            WatchdogConfig {
                timeout_ms: 50,
                grace_ms: 0,
                poll_ms: 10,
            },
            marker.clone(),
            killer,
        );
        // 等它觸發。
        let mut waited = 0;
        while marker.read().is_none() && waited < 2_000 {
            std::thread::sleep(Duration::from_millis(10));
            waited += 10;
        }
        assert_eq!(marker.read(), Some(SafeModeReason::Watchdog));
        // killer 被呼叫一次（在 marker 之後）。
        let mut waited = 0;
        while calls.lock().map(|list| list.is_empty()).unwrap_or(true) && waited < 2_000 {
            std::thread::sleep(Duration::from_millis(10));
            waited += 10;
        }
        assert_eq!(calls.lock().map(|list| list.len()).unwrap_or(0), 1);
        handle.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_heartbeat_does_not_trigger() {
        let dir = crate::util::scratch_dir("watchdog2");
        let marker = SafeModeMarker::new(dir.join("safe_mode"));
        let heartbeat = Arc::new(AtomicU64::new(crate::util::mono_ms()));
        let calls: Arc<Mutex<u32>> = Arc::new(Mutex::new(0));
        let counter = calls.clone();
        let killer: Arc<dyn Fn(i32) + Send + Sync> = Arc::new(move |_pid| {
            if let Ok(mut count) = counter.lock() {
                *count += 1;
            }
        });
        let handle = spawn_with(
            heartbeat.clone(),
            WatchdogConfig {
                timeout_ms: 10_000,
                grace_ms: 0,
                poll_ms: 10,
            },
            marker.clone(),
            killer,
        );
        // 持續更新心跳。
        for _ in 0..20 {
            heartbeat.store(crate::util::mono_ms(), Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.stop();
        assert!(marker.read().is_none(), "有心跳不得觸發");
        assert_eq!(calls.lock().map(|count| *count).unwrap_or(1), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
