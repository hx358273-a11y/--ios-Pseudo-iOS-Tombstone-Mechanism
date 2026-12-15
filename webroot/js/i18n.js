/* 三語字典：所有使用者可見文字都在這裡（含按鈕、提示、錯誤）。
   規則：程式碼與其他檔案不得出現任何作者資訊（見 about.json）。 */
(function () {
  const DICT = {
    'zh-TW': {
      'nav.process': '進程', 'nav.whitelist': '白名單', 'nav.settings': '設定',
      'process.view_grouped': '依 App', 'process.view_flat': '進程',
      'process.search': '搜尋名稱或包名',
      'process.filter_all': '全部', 'process.show_system': '系统', 'process.show_system': '系統', 'process.filter_frozen': '已凍結',
      'process.filter_grace': '倒數中', 'process.filter_bg': '背景', 'process.filter_fg': '前台',
      'process.empty': '目前沒有符合條件的 App。',
      'process.tag_frozen': '墓碑凍結中', 'process.tag_grace': '倒數緩衝中',
      'process.tag_bg': '背景運行中', 'process.tag_fg': '前台',
      'process.tag_exempt': '豁免中', 'process.tag_backoff': '退避中', 'process.tag_monitor': '模擬：將被凍結',
      'process.proc_pid': 'PID', 'process.proc_name': '進程名', 'process.proc_adj': 'ADJ',
      'process.proc_rss': 'RSS', 'process.proc_frozen': '凍結',
      'process.add_whitelist': '加入白名單', 'process.unfreeze': '解凍', 'process.remove_whitelist': '移出白名單',
      'whitelist.add_title': '新增白名單', 'whitelist.search_installed': '搜尋已安裝應用',
      'whitelist.manual_input': '手動輸入', 'whitelist.add': '加入',
      'whitelist.not_installed_confirm': '「{pkg}」尚未安裝，仍要加入白名單？',
      'whitelist.custom_section': '自訂白名單', 'whitelist.root_section': 'Root 管理器繼承',
      'whitelist.uninstalled_section': '已加入但未安裝', 'whitelist.remove': '移除',
      'whitelist.removed_undo': '已移除 {pkg}', 'whitelist.release_inherit': '解除繼承保護',
      'whitelist.total': '共 {n} 項', 'whitelist.empty': '尚未加入任何白名單。',
      'whitelist.risk': '解除繼承後，Root 授權的 App 可能被凍結而失去背景能力。確定要解除嗎？',
      'settings.about': '關於', 'settings.author': '作者', 'settings.version': '版本', 'about.unset': '未設定',
      'settings.project': '專案連結', 'settings.check_update': '檢查更新',
      'settings.language': '語言', 'settings.mode': '運作模式',
      'settings.grace_seconds': '退後台寬限時間', 'settings.smart_exemption': '智能豁免',
      'settings.export_logs': '导出日志', 'settings.export_hint': '把事件、统计、冻结清单、设置与日志尾部写到指定目录（需绝对路径）。',
      'settings.dir_download': '下载目录', 'settings.dir_tmp': '/data/local/tmp', 'settings.export_run': '导出',
      'settings.export_done': '已导出：{path}', 'settings.export_failed': '导出失败：{msg}',
      'settings.export_logs': '匯出日誌', 'settings.export_hint': '把事件、統計、凍結清單、設定與日誌尾端寫到指定目錄（需絕對路徑）。',
      'settings.dir_download': '下載目錄', 'settings.dir_tmp': '/data/local/tmp', 'settings.export_run': '匯出',
      'settings.export_done': '已匯出：{path}', 'settings.export_failed': '匯出失敗：{msg}',
      'settings.exempt_audio': '音訊播放中不凍結', 'settings.exempt_wakelock': '持有喚醒鎖不凍結',
      'settings.exempt_overlay': '懸浮窗／畫中畫不凍結', 'settings.appearance': '外觀',
      'settings.liquid_glass': '液態玻璃特效', 'settings.shield': '系統鐵律保護名單',
      'settings.diagnostics': '診斷與安全', 'settings.copy_probe': '複製 probe',
      'settings.events': '事件日誌', 'settings.emergency_unfreeze': '一鍵全數解凍',
      'mode.active': '積極', 'mode.monitor': '僅監控', 'mode.paused': '暫停',
      'mode.hint_active': '積極模式：會實際凍結符合條件的 App。',
      'mode.hint_monitor': '僅監控：不凍結任何 App，只模擬結果。',
      'mode.hint_paused': '暫停：停止管理並解凍所有由本模組凍結的 App。',
      'mode.confirm_active': '切到積極模式會真的凍結其他 App，確定要繼續？',
      'mode.rejected': '無法切換：{reason}',
      'shield.readonly': '唯讀；這些套件永遠不會被凍結。',
      'state.frozen': '已凍結', 'state.grace_countdown': '倒數中', 'state.running_bg': '背景',
      'state.foreground': '前台', 'state.exempt_active': '豁免中', 'state.backoff': '退避中',
      'state.protected_core': '核心保護', 'state.protected_system': '系統保護',
      'state.protected_user': '白名單', 'state.protected_root': 'Root 保護',
      'state.protected_vendor': '廠商保護', 'state.would_freeze': '模擬凍結',
      'state.cooldown': '冷卻中', 'state.unknown': '未知', 'state.freezing': '凍結中', 'state.thawing': '解凍中',
      'src.root_allowlist': 'Root 繼承', 'src.user_whitelist': '自訂白名單',
      'src.vendor_prefix': '廠商保護', 'src.protected_core_list': '核心清單',
      'src.system_flag': '系統應用', 'src.system_path': '系統路徑', 'src.shared_uid': '共享 UID',
      'src.self': '本模組', 'src.dynamic_role': '系統角色', 'src.ime': '輸入法', 'src.launcher': '桌面',
      'exempt.audio_active': '音訊播放中', 'exempt.media_session_active': '媒體播放中',
      'exempt.call_active': '通話中', 'exempt.wakelock_held': '持有喚醒鎖',
      'exempt.overlay_window': '懸浮視窗', 'exempt.vpn_active': 'VPN',
      'common.confirm': '確定', 'common.cancel': '取消', 'common.close': '關閉',
      'common.processing': '處理中…', 'common.success': '完成', 'common.failed': '失敗：{msg}',
      'common.copied': '已複製', 'common.loading': '載入中…',
      'banner.root_list_unavailable': 'Root 清單無法解析：只會凍結你明確確認的 App。',
      'banner.oem_conflict': '偵測到系統凍結器同時運作，建議在設定改用框架輔助模式。',
      'banner.safe_mode': '安全模式（{reason}）：目前只監控。',
      'banner.monitor': '目前是僅監控模式，不會凍結任何 App。', 'banner.clear_safe_mode': '清除安全模式',
      'diag.mode_only': '僅監控模式：只顯示結果。',
      'update.checking': '檢查更新中…', 'update.latest': '已是最新版本（{v}）',
      'update.available': '有新版本：{v}（目前 {cur}）', 'update.failed': '無法檢查更新（離線或被阻擋）',
      'status.engine': '引擎：{v}', 'status.frozen': '已凍結 {n} 個 App'
    },
    'zh-CN': {
      'nav.process': '进程', 'nav.whitelist': '白名单', 'nav.settings': '设置',
      'process.view_grouped': '按 App', 'process.view_flat': '进程',
      'process.search': '搜索名称或包名',
      'process.filter_all': '全部', 'process.filter_frozen': '已冻结',
      'process.filter_grace': '倒计时', 'process.filter_bg': '后台', 'process.filter_fg': '前台',
      'process.empty': '没有符合条件的 App。',
      'process.tag_frozen': '墓碑冻结中', 'process.tag_grace': '缓冲倒计时',
      'process.tag_bg': '后台运行中', 'process.tag_fg': '前台',
      'process.tag_exempt': '豁免中', 'process.tag_backoff': '退避中', 'process.tag_monitor': '模拟：将被冻结',
      'process.proc_pid': 'PID', 'process.proc_name': '进程名', 'process.proc_adj': 'ADJ',
      'process.proc_rss': 'RSS', 'process.proc_frozen': '冻结',
      'process.add_whitelist': '加入白名单', 'process.unfreeze': '解冻', 'process.remove_whitelist': '移出白名单',
      'whitelist.add_title': '新增白名单', 'whitelist.search_installed': '搜索已安装应用',
      'whitelist.manual_input': '手动输入', 'whitelist.add': '加入',
      'whitelist.not_installed_confirm': '「{pkg}」尚未安装，仍要加入白名单？',
      'whitelist.custom_section': '自定义白名单', 'whitelist.root_section': 'Root 管理器继承',
      'whitelist.uninstalled_section': '已加入但未安装', 'whitelist.remove': '移除',
      'whitelist.removed_undo': '已移除 {pkg}', 'whitelist.release_inherit': '解除继承保护',
      'whitelist.total': '共 {n} 项', 'whitelist.empty': '尚未加入任何白名单。',
      'whitelist.risk': '解除继承后，Root 授权的 App 可能被冻结而失去后台能力。确定解除吗？',
      'settings.about': '关于', 'settings.author': '作者', 'settings.version': '版本', 'about.unset': '未设置',
      'settings.project': '项目链接', 'settings.check_update': '检查更新',
      'settings.language': '语言', 'settings.mode': '运行模式',
      'settings.grace_seconds': '退后台宽限时间', 'settings.smart_exemption': '智能豁免',
      'settings.exempt_audio': '音频播放中不冻结', 'settings.exempt_wakelock': '持有唤醒锁不冻结',
      'settings.exempt_overlay': '悬浮窗／画中画不冻结', 'settings.appearance': '外观',
      'settings.liquid_glass': '液态玻璃特效', 'settings.shield': '系统铁律保护名单',
      'settings.diagnostics': '诊断与安全', 'settings.copy_probe': '复制 probe',
      'settings.events': '事件日志', 'settings.emergency_unfreeze': '一键全部解冻',
      'mode.active': '积极', 'mode.monitor': '仅监控', 'mode.paused': '暂停',
      'mode.hint_active': '积极模式：会实际冻结符合条件的 App。',
      'mode.hint_monitor': '仅监控：不冻结任何 App，只模拟结果。',
      'mode.hint_paused': '暂停：停止管理并解冻所有由本模块冻结的 App。',
      'mode.confirm_active': '切到积极模式会真的冻结其他 App，确定继续？',
      'mode.rejected': '无法切换：{reason}',
      'shield.readonly': '只读；这些软件包永远不会被冻结。',
      'state.frozen': '已冻结', 'state.grace_countdown': '倒计时', 'state.running_bg': '后台',
      'state.foreground': '前台', 'state.exempt_active': '豁免中', 'state.backoff': '退避中',
      'state.protected_core': '核心保护', 'state.protected_system': '系统保护',
      'state.protected_user': '白名单', 'state.protected_root': 'Root 保护',
      'state.protected_vendor': '厂商保护', 'state.would_freeze': '模拟冻结',
      'state.cooldown': '冷却中', 'state.unknown': '未知', 'state.freezing': '冻结中', 'state.thawing': '解冻中',
      'src.root_allowlist': 'Root 继承', 'src.user_whitelist': '自定义白名单',
      'src.vendor_prefix': '厂商保护', 'src.protected_core_list': '核心清单',
      'src.system_flag': '系统应用', 'src.system_path': '系统路径', 'src.shared_uid': '共享 UID',
      'src.self': '本模块', 'src.dynamic_role': '系统角色', 'src.ime': '输入法', 'src.launcher': '桌面',
      'exempt.audio_active': '音频播放中', 'exempt.media_session_active': '媒体播放中',
      'exempt.call_active': '通话中', 'exempt.wakelock_held': '持有唤醒锁',
      'exempt.overlay_window': '悬浮窗', 'exempt.vpn_active': 'VPN',
      'common.confirm': '确定', 'common.cancel': '取消', 'common.close': '关闭',
      'common.processing': '处理中…', 'common.success': '完成', 'common.failed': '失败：{msg}',
      'common.copied': '已复制', 'common.loading': '加载中…',
      'banner.root_list_unavailable': 'Root 清单无法解析：只会冻结你明确确认的 App。',
      'banner.oem_conflict': '检测到系统冻结器同时运行，建议在设置改用框架辅助模式。',
      'banner.safe_mode': '安全模式（{reason}）：目前只监控。',
      'banner.monitor': '目前是仅监控模式，不会冻结任何 App。', 'banner.clear_safe_mode': '清除安全模式',
      'diag.mode_only': '仅监控模式：只显示结果。',
      'update.checking': '检查更新中…', 'update.latest': '已是最新版本（{v}）',
      'update.available': '有新版本：{v}（当前 {cur}）', 'update.failed': '无法检查更新（离线或被阻挡）',
      'status.engine': '引擎：{v}', 'status.frozen': '已冻结 {n} 个 App'
    },
    en: {
      'nav.process': 'Processes', 'nav.whitelist': 'Whitelist', 'nav.settings': 'Settings',
      'process.view_grouped': 'By app', 'process.view_flat': 'Processes',
      'process.search': 'Search name or package',
      'process.filter_all': 'All', 'process.show_system': 'System', 'process.filter_frozen': 'Frozen',
      'process.filter_grace': 'Counting', 'process.filter_bg': 'Background', 'process.filter_fg': 'Foreground',
      'process.empty': 'No apps match the filter.',
      'process.tag_frozen': 'Frozen', 'process.tag_grace': 'Grace countdown',
      'process.tag_bg': 'Running in background', 'process.tag_fg': 'Foreground',
      'process.tag_exempt': 'Exempted', 'process.tag_backoff': 'Backoff', 'process.tag_monitor': 'Simulated: would freeze',
      'process.proc_pid': 'PID', 'process.proc_name': 'Name', 'process.proc_adj': 'ADJ',
      'process.proc_rss': 'RSS', 'process.proc_frozen': 'Frozen',
      'process.add_whitelist': 'Whitelist', 'process.unfreeze': 'Unfreeze', 'process.remove_whitelist': 'Remove',
      'whitelist.add_title': 'Add to whitelist', 'whitelist.search_installed': 'Search installed apps',
      'whitelist.manual_input': 'Enter package', 'whitelist.add': 'Add',
      'whitelist.not_installed_confirm': '"{pkg}" is not installed. Add anyway?',
      'whitelist.custom_section': 'Custom whitelist', 'whitelist.root_section': 'Root grant inheritance',
      'whitelist.uninstalled_section': 'Whitelisted but not installed', 'whitelist.remove': 'Remove',
      'whitelist.removed_undo': 'Removed {pkg}', 'whitelist.release_inherit': 'Release inheritance',
      'whitelist.total': '{n} entries', 'whitelist.empty': 'No whitelisted apps yet.',
      'whitelist.risk': 'Root apps may be frozen and lose background ability. Continue?',
      'settings.about': 'About', 'settings.author': 'Author', 'settings.version': 'Version', 'about.unset': 'Not set',
      'settings.project': 'Project', 'settings.check_update': 'Check for updates',
      'settings.language': 'Language', 'settings.mode': 'Mode',
      'settings.grace_seconds': 'Background grace period', 'settings.smart_exemption': 'Smart exemptions',
      'settings.export_logs': 'Export logs', 'settings.export_hint': 'Writes events, stats, frozen list, settings and the log tail into the given absolute directory.',
      'settings.dir_download': 'Download', 'settings.dir_tmp': '/data/local/tmp', 'settings.export_run': 'Export',
      'settings.export_done': 'Exported: {path}', 'settings.export_failed': 'Export failed: {msg}',
      'settings.exempt_audio': 'Do not freeze while audio plays', 'settings.exempt_wakelock': 'Do not freeze while holding a wakelock',
      'settings.exempt_overlay': 'Do not freeze overlays/PiP', 'settings.appearance': 'Appearance',
      'settings.liquid_glass': 'Liquid glass effects', 'settings.shield': 'System shield',
      'settings.diagnostics': 'Diagnostics & safety', 'settings.copy_probe': 'Copy probe',
      'settings.events': 'Event log', 'settings.emergency_unfreeze': 'Unfreeze everything',
      'mode.active': 'Active', 'mode.monitor': 'Monitor only', 'mode.paused': 'Paused',
      'mode.hint_active': 'Active: matching apps will really be frozen.',
      'mode.hint_monitor': 'Monitor only: nothing is frozen, results are simulated.',
      'mode.hint_paused': 'Paused: stops managing and unfreezes everything we froze.',
      'mode.confirm_active': 'Active mode will really freeze other apps. Continue?',
      'mode.rejected': 'Cannot switch: {reason}',
      'shield.readonly': 'Read-only; these packages are never frozen.',
      'state.frozen': 'Frozen', 'state.grace_countdown': 'Counting', 'state.running_bg': 'Background',
      'state.foreground': 'Foreground', 'state.exempt_active': 'Exempted', 'state.backoff': 'Backoff',
      'state.protected_core': 'Core protected', 'state.protected_system': 'System protected',
      'state.protected_user': 'Whitelisted', 'state.protected_root': 'Root protected',
      'state.protected_vendor': 'Vendor protected', 'state.would_freeze': 'Would freeze',
      'state.cooldown': 'Cooldown', 'state.unknown': 'Unknown', 'state.freezing': 'Freezing', 'state.thawing': 'Thawing',
      'src.root_allowlist': 'Root grant', 'src.user_whitelist': 'Whitelist',
      'src.vendor_prefix': 'Vendor', 'src.protected_core_list': 'Core list',
      'src.system_flag': 'System app', 'src.system_path': 'System path', 'src.shared_uid': 'Shared UID',
      'src.self': 'This module', 'src.dynamic_role': 'System role', 'src.ime': 'IME', 'src.launcher': 'Launcher',
      'exempt.audio_active': 'Audio playing', 'exempt.media_session_active': 'Media playing',
      'exempt.call_active': 'In call', 'exempt.wakelock_held': 'Wakelock held',
      'exempt.overlay_window': 'Overlay', 'exempt.vpn_active': 'VPN',
      'common.confirm': 'Confirm', 'common.cancel': 'Cancel', 'common.close': 'Close',
      'common.processing': 'Working…', 'common.success': 'Done', 'common.failed': 'Failed: {msg}',
      'common.copied': 'Copied', 'common.loading': 'Loading…',
      'banner.root_list_unavailable': 'Root list unreadable: only explicitly confirmed apps are frozen.',
      'banner.oem_conflict': 'A system freezer is active; consider framework-assist mode.',
      'banner.safe_mode': 'Safe mode ({reason}): monitoring only.',
      'banner.monitor': 'Monitor-only mode: nothing is frozen.', 'banner.clear_safe_mode': 'Clear safe mode',
      'diag.mode_only': 'Monitor only: results are simulated.',
      'update.checking': 'Checking…', 'update.latest': 'Up to date ({v})',
      'update.available': 'New version: {v} (current {cur})', 'update.failed': 'Update check failed (offline or blocked)',
      'status.engine': 'Engine: {v}', 'status.frozen': '{n} apps frozen'
    }
  };

  const LANGS = ['zh-TW', 'zh-CN', 'en'];
  let current = 'zh-TW';

  function detect() {
    const nav = (navigator.language || 'zh-TW').toLowerCase();
    if (nav.startsWith('zh-cn') || nav.startsWith('zh-hans')) return 'zh-CN';
    if (nav.startsWith('zh')) return 'zh-TW';
    if (nav.startsWith('en')) return 'en';
    return 'zh-TW';
  }

  function setLang(lang) {
    current = LANGS.includes(lang) ? lang : detect();
    document.documentElement.lang = current;
    apply();
  }

  function t(key, vars) {
    const table = DICT[current] || DICT['zh-TW'];
    let text = table[key] || DICT['zh-TW'][key] || key;
    if (vars) {
      for (const k of Object.keys(vars)) text = text.replace(new RegExp('\\{' + k + '\\}', 'g'), String(vars[k]));
    }
    return text;
  }

  function apply() {
    for (const el of document.querySelectorAll('[data-i18n]')) {
      const key = el.getAttribute('data-i18n');
      // 不覆蓋含子元素的容器（例如 label 內有 span）。
      if (el.children.length === 0) el.textContent = t(key);
    }
    for (const el of document.querySelectorAll('[data-i18n-placeholder]')) {
      el.setAttribute('placeholder', t(el.getAttribute('data-i18n-placeholder')));
    }
  }

  window.IT = window.IT || {};
  window.IT.i18n = { t, setLang, apply, detect, get lang() { return current; }, LANGS };
})();
