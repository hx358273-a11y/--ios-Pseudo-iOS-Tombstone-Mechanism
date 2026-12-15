# iTombstone Pro (Rust Edition) ❄️

[English](README.md) | [繁體中文](README_zh-TW.md) | **简体中文**

[![License](https://shields.io)](LICENSE)
[![Language](https://shields.io)]()
[![Platform](https://shields.io)]()
[![Root](https://shields.io)]()

一款基于原生 Rust 守护引擎（`itombstoned`）与离线“液态玻璃 (Liquid Glass)”WebUI 的伪-iOS 内核级墓碑后台管理模块。通过 Linux `cgroup v2 freezer` 与 `BINDER_FREEZE` 双引擎机制冻结闲置的第三方应用程序，在保留后台状态、实现点开秒速恢复的同时，彻底消除后台 CPU 唤醒与耗电，并以最高等级防护确保系统服务绝对不被误冻。

---

## ✨ 核心架构与特色

* **真·内核级双引擎墓碑 (`cgroup` + `BINDER_FREEZE`)**：
  * 严格遵循 `BINDER_FREEZE` ioctl 搭配 `cgroup v2` / `cgroup v1` freezer 顺序，彻底杜绝单纯冻结进程导致的同步 Binder 事务阻塞或 `system_server` 卡死（ANR）。
  * 冻结后后台 CPU 占用归零，且无需杀掉进程，再次切换回 App 时免重新冷启动、毫秒级无缝恢复画面。
* **七重安全过滤器与系统应用零容忍原则**：
  * **系统应用硬性免疫**：严格过滤所有 `app_id < 10000` 系统进程、系统分区路径（`/system`、`/vendor`、`/product`、`/odm`、`/apex`）、共用 UID（`sharedUserId`）套件、GMS/FCM 推送核心、输入法、系统桌面、WebView 与各类 Root 管理器，**绝不冻结任何系统应用**。
  * **Root 管理器白名单自动继承**：自动检测并同步 KernelSU、KernelSU-Next、SukiSU Ultra、APatch 与 Magisk 已授权 Root 的应用纳入默认白名单（解析异常时采 `fail-closed` 保守放行，防止误冻 Root 工具）。
  * **智能活动行为豁免**：自动识别并延后冻结正在播放音频、通话中、持有唤醒锁（WakeLock）、显示悬浮窗/画中画，或执行进行中前台服务/VPN 的应用程序。
* **毫秒级极速唤醒触发器（`< 100ms`）**：
  * 通过常驻文件描述符与 `timerfd` 低开销监控冻结集合（集合为空时自动降为低功耗待机）。
  * 当检测到目标 App 的 `oom_score_adj` 降至 `900` 以下、进入 `top-app` 群组，或收到异步/同步 Binder 调用时，于毫秒内抢先解冻（支持收到通知时短暂唤醒数秒接收消息后再自动冻结）。
* **多层防死锁与崩溃自愈保险**：
  * **Guardian 守护子进程**：启动时 fork 出极简 `--guardian` 子进程并以匿名管道相连；无论主进程因任何原因（包含 `SIGKILL` 强杀）终止，Guardian 都会在瞬间自动解冻所有已冻结进程。
  * **开机守卫与完整还原**：具备 `frozen.state` 原子持久化、连续重启保护（Boot Guard）、模块停用/移除即时检测，以及独立紧急解冻指令 `unfreeze-all --force`。
* **零依赖离线液态玻璃 WebUI**：
  * 纯原生 HTML5 / CSS3 / Vanilla JS 打造，支持实时状态仪表盘、模拟模式预览、白名单一键管理、事件时间轴与繁体中文 / 简体中文 / English 三语切换。

---

## 📱 兼容性矩阵

| Root 管理器 | 白名单同步来源 | WebUI 打开方式 | 默认冻结引擎 |
| :--- | :--- | :--- | :--- |
| **KernelSU / KernelSU-Next** | `ksud` / `.allowlist` | 管理器内置 WebUI 按钮 | `cgroup v2` + `Binder` |
| **SukiSU Ultra** | `ksud` / `.allowlist` | 管理器内置 WebUI 按钮 | `cgroup v2` + `Binder` |
| **APatch** | `package_config` | 管理器内置 WebUI 按钮 | `cgroup v2` + `Binder` |
| **Magisk** | `magisk --sqlite` | 搭配 KsuWebUI 独立版或 CLI | `cgroup v2` + `Binder` |

* **支持架构**：`arm64-v8a`（`aarch64-unknown-linux-musl` 静态链接可执行文件）
* **支持系统**：Android 12 ~ 16（支持 HyperOS、ColorOS、类原生 AOSP 等系统）

---

## 🚀 安装与使用步骤

1. 前往 [Releases](../../releases) 页面下载最新版本的 `iTombstone_Pro_v2.0_Rust.zip`。
2. 打开 **KernelSU**、**SukiSU Ultra**、**APatch** 或 **Magisk**，从本地刷入压缩包后**重新启动设备**。
3. 开机后请等待约 **20 秒**，让守护进程（`itombstoned`）完成内核能力探测与初始化。
4. **打开控制台**：
   * 在 Root 管理器的模块列表中点击 **WebUI** 按钮（或使用 KsuWebUI 独立版打开）。
5. **先于“仅监控模拟模式”下确认白名单**：
   * 首次安装后默认为 **`monitor_only`（仅监控模拟模式）**，不会实际冻结任何应用。请先检视“若启用将会冻结的应用列表”，将需要实时接收推送的通讯软件（如微信、QQ、LINE、WhatsApp、Telegram 等）加入自定义白名单后，再手动切换为 **`active`（积极墓碑模式）**。

---

## ⚠️ 已知限制（诚实声明）

* **内存占用特性**：墓碑机制是冻结进程的 CPU 调度（实现后台 `0%` CPU 耗电）并将状态保留在内存中以达成秒开，不会像“强制停止”那样释放物理 RAM。
* **非 FCM 长连接推送**：依赖自建长连接而非 Google FCM 推送的通讯软件，在冻结期间将无法实时收到新消息，请务必将此类应用加入白名单。
* **内核接口需求**：真·内核墓碑引擎需要内核支持 `cgroup freezer` 与 `BINDER_FREEZE` ioctl（Android 12+ GKI 内核默认具备）。若设备内核不支持，模块将安全降级为仅监控模式或框架辅助模式。

---

## 🛠️ CLI 与诊断指令

亦可通过 Root 终端直接查询硬件探测报告或执行紧急解冻（输出皆为标准 JSON 格式）：

```bash
/data/adb/modules/itombstone_pro/bin/itombstoned status
/data/adb/modules/itombstone_pro/bin/itombstoned probe --json
/data/adb/modules/itombstone_pro/bin/itombstoned list-apps --filter frozen
/data/adb/modules/itombstone_pro/bin/itombstoned unfreeze-all --force
```

---

## 📄 免责声明与开源授权

本项目仅供进阶玩家与系统调度研究使用。冻结后台应用程序可能导致部分非白名单应用推送延迟，使用前请依个人需求配置白名单，开发者不对任何设备异常负责。

本项目采用 **GNU General Public License v3.0 (GPL-3.0)** 授权条款开源，详情请参阅 [LICENSE](LICENSE)。

---

## 更新记录（v2.0.5）

* **修复白名单无法保存**：可写数据（`whitelist.json`、`settings.json`、`state/`、`run/`、`logs/`）移至 `/data/adb/itombstone_pro/`，重刷模块不再覆盖设置。
* **写入后读回验证**：保存失败会立即回报并写入日志。
* **开机软件包索引**：开机时 `cmd package list` 可能尚未就绪，索引改为每 3 秒重试直到完整。
* **版本**：`v2.0.5`（versionCode 20005）。
