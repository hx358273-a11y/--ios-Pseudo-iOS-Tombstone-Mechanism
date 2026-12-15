/* 核心：KsuWebUI 橋接、模擬模式、格式化、Toast。
   規則：所有後端字串都用 textContent 注入；本檔不拼 HTML 字串。 */
(function () {
  const BIN = '/data/adb/modules/itombstone_pro/bin/itombstoned';
  const IT = (window.IT = window.IT || {});

  IT.state = {
    mode: 'monitor_only',
    engine: 'none',
    version: '',
    lang: 'auto',
    glass: true,
    status: null,
    apps: [],
    procs: [],
    settings: null,
    issues: [],
    busy: false
  };

  const t = (k, v) => IT.i18n.t(k, v);

  /* ------------------------------------------------------------ 橋接層 --- */
  let seq = 0;

  function ksuAvailable() {
    return typeof window.ksu !== 'undefined' && typeof window.ksu.exec === 'function';
  }

  function shellQuote(value) {
    return "'" + String(value).replace(/'/g, "'\\''") + "'";
  }

  function buildCommand(argv) {
    return [BIN].concat(argv.map(shellQuote)).join(' ');
  }

  /* 模擬模式：讓電腦瀏覽器也能預覽（規格 7.1）。 */
  function mockResponse(argv) {
    const cmd = argv[0];
    const now = Date.now();
    if (cmd === 'status') {
      return {
        ok: true, schema_version: 2, ts_ms: now, id: 'mock',
        data: {
          daemon: { pid: 4321, status: 'running', version: '2.0.0', started_ts_ms: now - 7200000,
            uptime_ms: 7200000, mode: 'monitor_only', safe_mode: false, safe_mode_reason: null,
            boot_guard_count: 0, watchdog_ok: true, guardian_alive: true, config_error: null },
          engine: { kind: 'cgroup_v2_binder', available: true, detail: {} },
          frozen: { app_count: 0, proc_count: 0, rss_kb_total: 0, entries: [] },
          stats: { freeze_count: 0, unfreeze_count: 0, freeze_fail_count: 0, wake_count_total: 0,
            wake_by_reason: { t1_adj_drop: 0, t2_async_recv: 0, t2_sync_recv: 0, t3_top_app: 0, t4_event: 0 },
            est_saved_cpu_ms: 0, estimation_note: '估計值' },
          protection: { root_provider: 'kernelsu', root_inherit_count: 2, root_list_unavailable: false,
            root_list_error: null, user_whitelist_count: 1, core_protected_count: 18, vendor_protected_count: 12 },
          issues: [], monitor: { would_freeze_count: 2 }
        }
      };
    }
    if (cmd === 'list_apps') {
      const sample = [
        ['com.example.game', 10234, 2, 'would_freeze', 0],
        ['jp.naver.line.android', 10236, 3, 'protected_user', 0],
        ['com.example.reader', 10237, 1, 'foreground', 0]
      ];
      return {
        ok: true, schema_version: 2, ts_ms: now, id: 'mock',
        data: {
          filter: argv[2] || 'all', total: sample.length, generated_ts_ms: now,
          entries: sample.map(([pkg, uid, n, st]) => ({
            package: pkg, label: pkg, uid, user_id: 0, app_id: uid,
            pids: Array.from({ length: n }, (_, i) => 12000 + i),
            processes: Array.from({ length: n }, (_, i) => ({
              pid: 12000 + i, process_name: i === 0 ? pkg : pkg + ':sub' + i,
              oom_score_adj: 950, rss_kb: 8192 * (i + 1), frozen: false
            })),
            process_count: n, state: st, state_detail: {}, protection_sources: st === 'protected_user' ? ['user_whitelist'] : [],
            engine: null, frozen_duration_ms: null, grace_remaining_ms: st === 'would_freeze' ? 4200 : null,
            rss_kb_total: 8192 * n, wake_count_24h: 2, sync_recv_count: 0,
            is_whitelisted: st === 'protected_user', root_inherit: true, would_freeze: st === 'would_freeze'
          }))
        }
      };
    }
    if (cmd === 'list_processes') {
      const apps = mockResponse(['list_apps']).data.entries;
      const entries = [];
      for (const app of apps) for (const proc of app.processes) entries.push({
        package: app.package, uid: app.uid, pid: proc.pid, process_name: proc.process_name,
        oom_score_adj: proc.oom_score_adj, rss_kb: proc.rss_kb, frozen: proc.frozen
      });
      return { ok: true, schema_version: 2, ts_ms: now, id: 'mock',
        data: { filter: 'all', total: entries.length, generated_ts_ms: now, entries } };
    }
    if (cmd === 'list_whitelist') {
      return { ok: true, schema_version: 2, ts_ms: now, id: 'mock',
        data: {
          custom: [{ package: 'jp.naver.line.android', installed: true, note: '', source: 'user' }],
          root_inherit: [{ package: 'com.example.rooted', uid: 10235, installed: true, inherit: true, waived: false }],
          extra_protect: { packages: [], uids: [] }, vendor_waived: [],
          counts: { custom: 1, root_inherit: 1, uninstalled: 0, uid_only: 0 }
        } };
    }
    if (cmd === 'get_config') {
      return { ok: true, schema_version: 2, ts_ms: now, id: 'mock',
        data: { settings: { schema_version: 2, mode: 'monitor_only', grace_seconds: 10,
          smart_exemption: { enabled: true, audio_playing: true, wakelock_held: true, overlay_or_pip: true },
          ui: { language: 'auto', liquid_glass: true }, engine_preference: 'auto' } } };
    }
    if (cmd === 'list_protected') {
      return { ok: true, schema_version: 2, ts_ms: now, id: 'mock',
        data: { readonly: true, counts: { core: 18, vendor_prefixes: 12, root_eco: 6, managers: 1, self: 1 },
          core: [{ package: 'com.android.systemui', reason: 'core' }],
          vendor: [{ prefix: 'com.xiaomi.', reason: 'vendor_prefix' }],
          root_eco: [{ package: 'me.weishu.kernelsu' }], dynamic: ['ime', 'launcher'],
          managers: [{ package: 'me.weishu.kernelsu', kind: 'kernelsu', source: 'daemon_component' }],
          self_packages: ['com.itombstone.pro'] } };
    }
    if (cmd === 'version') {
      return { ok: true, schema_version: 2, ts_ms: now, id: 'mock',
        data: { name: 'iTombstone Pro', version: '2.0.0', version_code: 20000,
          build_target: 'aarch64-unknown-linux-musl', daemon_schema_version: 2, rules_version: 3 } };
    }
    if (cmd === 'events_tail') {
      return { ok: true, schema_version: 2, ts_ms: now, id: 'mock',
        data: { count: 2, truncated: false, lines: [
          { ts_ms: now - 5000, level: 'info', action: 'freeze', package: 'com.example.game', uid: 10234, result: 'ok' },
          { ts_ms: now - 1000, level: 'info', action: 'unfreeze', package: 'com.example.game', uid: 10234, reason: 't1_adj_drop' }
        ] } };
    }
    return { ok: true, schema_version: 2, ts_ms: now, id: 'mock', data: { mock: true, cmd } };
  }

  function execCmd(argv, options) {
    const timeoutMs = (options && options.timeoutMs) || 8000;
    if (!ksuAvailable()) {
      return new Promise((resolve) => setTimeout(() => resolve(mockResponse(argv)), 60));
    }
    return new Promise((resolve, reject) => {
      const cbName = '__itomb_cb_' + ++seq + '_' + Date.now();
      let settled = false;
      const finish = (fn, value) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        try { delete window[cbName]; } catch (e) { window[cbName] = undefined; }
        fn(value);
      };
      const parse = (text) => {
        try { finish(resolve, JSON.parse(String(text).trim())); }
        catch (e) { finish(reject, { code: 'E_JSON_PARSE', message: '無法解析後端輸出' }); }
      };
      const timer = setTimeout(() => finish(reject, { code: 'E_IPC_TIMEOUT', message: '逾時' }), timeoutMs);
      window[cbName] = (errno, stdout, stderr) => {
        // CLI 出錯時會把錯誤 envelope 印到 stdout 並以非零碼退出；這裡必須先試著解析，
        // 否則前端只會看到「errno 5」而看不到真正的原因（例如安全模式拒絕切換）。
        const text = String(stdout || '').trim();
        if (text.startsWith('{')) {
          try {
            const parsed = JSON.parse(text);
            if (errno && parsed && parsed.ok !== false) {
              finish(reject, {
                code: 'E_IPC_PROTOCOL',
                message: String(stderr || 'exit ' + errno)
              });
            } else {
              finish(resolve, parsed);
            }
            return;
          } catch (e) { /* fall through */ }
        }
        if (errno) finish(reject, { code: 'E_IPC_PROTOCOL', message: String(stderr || 'errno ' + errno) });
        else finish(reject, { code: 'E_JSON_PARSE', message: '無法解析後端輸出' });
      };
      try {
        const cmd = buildCommand(argv);
        const ret = window.ksu.exec(cmd, '{}', cbName);
        if (typeof ret === 'string') parse(ret); // 舊版同步 API
      } catch (e) {
        finish(reject, { code: 'E_INTERNAL', message: String(e && e.message ? e.message : e) });
      }
    });
  }

  /** 呼叫後端並在失敗時丟出可顯示的錯誤。 */
  async function call(argv, options) {
    let res = await execCmd(argv, options);
    // 容錯：舊版 CLI 可能把 envelope 再包一層（{"data":{"data":{...}}}），
    // 實機上就是這個形狀讓 status.daemon 變成 undefined。這裡最多拆三層。
    let guard = 0;
    while (res && res.ok === true && res.data && res.data.ok === true && guard < 3) {
      res = res.data;
      guard += 1;
    }
    if (!res || res.ok !== true) {
      const err = (res && res.error) || { code: 'E_UNKNOWN', message: '未知錯誤' };
      const e = new Error(err.message || err.code);
      e.code = err.code;
      e.detail = err.detail;
      throw e;
    }
    return res.data === undefined ? res : res.data;
  }

  /* ------------------------------------------------------------ 顯示層 --- */
  let toastTimer = null;
  function toast(message, isError) {
    const el = document.getElementById('toast');
    if (!el) return;
    el.textContent = message;
    el.hidden = false;
    el.classList.toggle('error', !!isError);
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.hidden = true; }, 2600);
  }

  function fmtBytesKB(kb) {
    if (kb >= 1024 * 1024) return (kb / 1024 / 1024).toFixed(1) + ' GB';
    if (kb >= 1024) return (kb / 1024).toFixed(1) + ' MB';
    return Math.round(kb) + ' KB';
  }

  function fmtDuration(ms) {
    if (!ms || ms < 0) return '—';
    if (ms < 1000) return Math.round(ms) + 'ms';
    const s = Math.floor(ms / 1000);
    if (s < 60) return s + 's';
    const m = Math.floor(s / 60);
    if (m < 60) return m + 'm' + (s % 60) + 's';
    return Math.floor(m / 60) + 'h' + (m % 60) + 'm';
  }

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  /** 直接執行 shell 命令並回傳 stdout（update.js 的 curl 用）。 */
  function execRaw(command, timeoutMs) {
    if (!ksuAvailable()) return Promise.reject(new Error('no ksu'));
    return new Promise((resolve, reject) => {
      const cbName = '__itomb_raw_' + ++seq + '_' + Date.now();
      let settled = false;
      const finish = (fn, value) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        try { delete window[cbName]; } catch (e) { window[cbName] = undefined; }
        fn(value);
      };
      const timer = setTimeout(() => finish(reject, new Error('timeout')), timeoutMs || 20000);
      window[cbName] = (errno, stdout) => {
        if (errno) finish(reject, new Error('errno ' + errno));
        else finish(resolve, String(stdout || ''));
      };
      try { window.ksu.exec(command, '{}', cbName); }
      catch (e) { finish(reject, e); }
    });
  }

  function isMock() { return !ksuAvailable(); }

  /* WebView 的 window.confirm 常常沒有實作（靜默回 false），因此用頁內對話框。 */
  let confirmResolver = null;
  function askConfirm(message, okLabel, cancelLabel) {
    const box = document.getElementById('confirm');
    const text = document.getElementById('confirm-text');
    const ok = document.getElementById('confirm-ok');
    const cancel = document.getElementById('confirm-cancel');
    if (!box || !text || !ok || !cancel) return Promise.resolve(window.confirm(message));
    text.textContent = message;
    ok.textContent = okLabel || t('common.confirm');
    cancel.textContent = cancelLabel || t('common.cancel');
    box.hidden = false;
    const settle = (value) => {
      box.hidden = true;
      ok.removeEventListener('click', onOk);
      cancel.removeEventListener('click', onCancel);
      const resolve = confirmResolver;
      confirmResolver = null;
      if (resolve) resolve(value);
    };
    const onOk = () => settle(true);
    const onCancel = () => settle(false);
    ok.addEventListener('click', onOk);
    cancel.addEventListener('click', onCancel);
    box.addEventListener('click', (ev) => { if (ev.target === box) settle(false); }, { once: true });
    return new Promise((resolve) => { confirmResolver = resolve; });
  }

  IT.core = {
    execCmd, call, execRaw, toast, confirm: askConfirm,
    fmtBytesKB, fmtDuration, el, isMock, ksuAvailable, t
  };
})();
