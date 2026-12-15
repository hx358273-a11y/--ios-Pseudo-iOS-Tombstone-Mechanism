# iTombstone Pro (Rust Edition) ❄️

**English** | [繁體中文](README_zh-TW.md) | [简体中文](README_zh-CN.md)

[![License](https://shields.io)](LICENSE)
[![Language](https://shields.io)]()
[![Platform](https://shields.io)]()
[![Root](https://shields.io)]()

A true kernel-level iOS-style tombstone background management module built with a native Rust daemon (`itombstoned`) and an offline Liquid Glass WebUI. Engineered to suspend inactive third-party apps via Linux `cgroup v2 freezer` + `BINDER_FREEZE` without killing processes, delivering zero background CPU drain and instant millisecond wakeup while strictly protecting system services.

---

## ✨ Core Architecture & Features

* **Dual-Engine Kernel Tombstone (`cgroup` + `BINDER_FREEZE`)**:
  * Combines `BINDER_FREEZE` ioctl with `cgroup v2` / `cgroup v1` freezer—preventing synchronous Binder transaction deadlocks or `system_server` ANRs when suspending background processes.
  * Preserves app state in memory without killing processes; apps resume instantaneously upon user interaction without cold-start reloads.
* **7-Layer Safety Filter & Zero-Tolerance System Shield**:
  * **Strict System App Immunity**: Automatically excludes all `app_id < 10000` processes, system partitions (`/system`, `/vendor`, `/product`, `/odm`, `/apex`), `sharedUserId` system groups, GMS/FCM, IMEs, Launchers, WebView, and Root managers.
  * **Automatic Root Whitelist Inheritance**: Dynamically syncs authorized apps from KernelSU, KernelSU-Next, SukiSU Ultra, APatch, and Magisk (`fail-closed` on parse error).
  * **Smart Activity Exemptions**: Defers freezing for apps actively playing audio, recording, holding wake locks, displaying overlays/PiP, or running ongoing foreground services/VPNs.
* **Millisecond Instant Unfreeze Triggers (`< 100ms`)**:
  * Monitors frozen processes via persistent file descriptors and `timerfd` (stepping down to low-power idle when the frozen set is empty).
  * Immediately thaws apps when `oom_score_adj` drops below `900`, when entering `top-app` cpuset, or upon receiving asynchronous/synchronous Binder transactions (with temporary wakeup windows for push notifications).
* **Multi-Layer Anti-Deadlock & Crash Safety**:
  * **Guardian Watchdog Process**: Forks a minimal `--guardian` child linked via anonymous pipe; if the main daemon terminates for any reason (including `SIGKILL`), Guardian immediately unfreezes all suspended apps.
  * **Boot Guard & Fail-Safe**: Includes atomic `frozen.state` persistence, boot-loop protection, module disable/remove detection, and `unfreeze-all --force` recovery.
* **Offline Liquid Glass WebUI**:
  * Built with zero external dependencies (pure HTML5/CSS3/Vanilla JS) featuring real-time telemetry, per-app whitelist controls, simulation preview mode, and trilingual support.

---

## 📱 Compatibility Matrix

| Root Solution | Whitelist Sync | WebUI Access | Engine Support |
| :--- | :--- | :--- | :--- |
| **KernelSU / KernelSU-Next** | `ksud` / `.allowlist` | Built-in KsuWebUI | `cgroup v2` + `Binder` |
| **SukiSU Ultra** | `ksud` / `.allowlist` | Built-in KsuWebUI | `cgroup v2` + `Binder` |
| **APatch** | `package_config` | Built-in KsuWebUI | `cgroup v2` + `Binder` |
| **Magisk** | `magisk --sqlite` | KsuWebUI Standalone / CLI | `cgroup v2` + `Binder` |

* **Supported Architecture**: `arm64-v8a` (`aarch64-unknown-linux-musl` static binary)
* **Supported OS**: Android 12 ~ 16 (HyperOS, ColorOS, AOSP, etc.)

---

## 🚀 Installation & Usage

1. Download the latest `iTombstone_Pro_v2.0_Rust.zip` from the [Releases](../../releases) page.
2. Flash the ZIP in **KernelSU**, **SukiSU Ultra**, **APatch**, or **Magisk**, then **reboot** your device.
3. Wait about **20 seconds** after boot for the daemon (`itombstoned`) to complete hardware probing and initialization.
4. **Open the Control Panel**:
   * Tap **WebUI** on the module card in your Root manager (or use KsuWebUI Standalone).
5. **Verify in `monitor_only` Mode First**:
   * By default, the module starts in **Monitor-Only Simulation Mode** without freezing any apps. Review the simulated freeze list and add your essential instant messaging apps (e.g., LINE, WhatsApp, WeChat, Telegram) to the custom whitelist before switching to **Active Tombstone Mode**.

---

## ⚠️ Known Limitations (Honest Disclosure)

* **Memory Footprint**: Tombstone freezing suspends CPU scheduling (`0%` background CPU usage) while keeping app state in RAM for instant resume; it does not free physical memory like force-stopping.
* **Non-FCM Push Notifications**: Apps relying on self-hosted persistent TCP/WebSocket connections rather than Google FCM cannot receive real-time messages while frozen unless added to the whitelist.
* **Kernel Requirements**: True kernel tombstone mode requires a kernel with `cgroup freezer` and `BINDER_FREEZE` ioctl support (standard on Android 12+ GKI kernels). Devices lacking these interfaces will safely fall back to monitor-only or framework-assist mode.

---

## 🛠️ CLI & Diagnostics Reference

You can inspect hardware capabilities and manage the daemon directly via root shell (all outputs are structured JSON):

```bash
/data/adb/modules/itombstone_pro/bin/itombstoned status
/data/adb/modules/itombstone_pro/bin/itombstoned probe --json
/data/adb/modules/itombstone_pro/bin/itombstoned list-apps --filter frozen
/data/adb/modules/itombstone_pro/bin/itombstoned unfreeze-all --force
```

---

## 📄 Disclaimer & License

This tool is intended for power users and system optimization research. Modifying process scheduling and freezing background applications carries potential risks such as delayed notifications. Use at your own responsibility.

Licensed under the **GNU General Public License v3.0 (GPL-3.0)**. See [LICENSE](LICENSE) for details.

---

## Changelog (v2.0.5)

* **Fixed whitelist not persisting**: writable data (`whitelist.json`, `settings.json`, `state/`, `run/`, `logs/`) now lives in `/data/adb/itombstone_pro/` instead of the module directory, so reinstalling/updating the module no longer wipes user settings. Legacy files are migrated on first start.
* **Read-after-write verification**: failing to save the whitelist now reports an error and logs it immediately.
* **Boot package index**: `cmd package list` can fail right after boot (`PkgCacheStale`); the index is now rebuilt every 3 seconds until complete.
* **Version**: `v2.0.5` (versionCode 20005).
