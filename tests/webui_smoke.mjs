// WebUI 煙霧測試（jsdom）：載入 index.html + 全部 JS，模擬 ksu.exec 的後端回應，
// 依序切換三頁並驗證渲染結果。
//
// 這支測試是為了防住「模組層變數被區域變數遮蔽 → TDZ → 整頁空白」這類錯誤
// （實機曾出現 `Cannot access 'ui' before initialization`）。
//
// 執行：
//   npm install --no-save jsdom
//   node tests/webui_smoke.mjs

import { JSDOM } from 'jsdom';
import fs from 'node:fs';
import path from 'node:path';

import { fileURLToPath } from 'node:url';
const ROOT = fileURLToPath(new URL('../webroot', import.meta.url));
const html = fs.readFileSync(path.join(ROOT, 'index.html'), 'utf8');
const dom = new JSDOM(html, { url: 'file://' + ROOT + '/index.html', runScripts: 'outside-only', pretendToBeVisual: true });
const { window } = dom;

const errors = [];
window.addEventListener('error', (e) => errors.push('window.onerror: ' + e.message));
window.addEventListener('unhandledrejection', (e) => errors.push('unhandled: ' + String(e.reason && e.reason.message || e.reason)));

// 讓 fetch('about.json') 在 Node 下可讀（jsdom 的 file:// fetch 不支援）
window.fetch = async (input) => {
  const url = String(input);
  if (url.includes('about.json')) {
    const body = fs.readFileSync(path.join(ROOT, 'about.json'), 'utf8');
    return { ok: true, json: async () => JSON.parse(body) };
  }
  if (url.includes('api.github.com')) {
    return { ok: true, json: async () => ({ tag_name: 'v2.0.2', html_url: 'https://example/rel' }) };
  }
  throw new Error('unexpected fetch ' + url);
};

const now = Date.now();
const envelope = (data) => JSON.stringify({ ok: true, schema_version: 2, ts_ms: now, id: 'mock', data });
const settings = {
  schema_version: 2, mode: 'monitor_only', grace_seconds: 10,
  smart_exemption: { enabled: true, audio_playing: true, wakelock_held: true, overlay_or_pip: true },
  ui: { language: 'zh-TW', liquid_glass: true }
};
const apps = [
  { package: 'com.example.game', label: 'Game', uid: 10234, user_id: 0, app_id: 10234,
    pids: [12001], processes: [{ pid: 12001, process_name: 'com.example.game', oom_score_adj: 950, rss_kb: 8192, frozen: false }],
    process_count: 1, state: 'would_freeze', state_detail: {}, protection_sources: [], engine: null,
    frozen_duration_ms: null, grace_remaining_ms: 4200, rss_kb_total: 8192, wake_count_24h: 1,
    sync_recv_count: 0, is_whitelisted: false, root_inherit: false, would_freeze: true },
  { package: 'com.android.camera', label: 'Camera', uid: 10159, user_id: 0, app_id: 10159,
    pids: [12002], processes: [], process_count: 1, state: 'protected_core', state_detail: {},
    protection_sources: ['protected_core_list'], engine: null, frozen_duration_ms: null,
    grace_remaining_ms: null, rss_kb_total: 1024, wake_count_24h: 0, sync_recv_count: 0,
    is_whitelisted: false, root_inherit: false, would_freeze: false },
];

window.ksu = {
  exec(command, _opts, cb) {
    const name = String(command);
    let payload;
    if (name.includes('curl')) {
      payload = JSON.stringify({ tag_name: 'v2.0.2', html_url: 'https://example/rel' });
      setTimeout(() => window[cb](0, payload, ''), 0);
      return;
    }
    if (name.includes('about.json')) return;
    const cmd = (name.match(/itombstoned'?\s+'?([a-z-]+)/) || [])[1] || '';
    switch (cmd) {
      case 'status': payload = envelope({ daemon: { pid: 1, status: 'running', version: '2.0.4', started_ts_ms: now, uptime_ms: 1000, mode: 'monitor_only', safe_mode: false, safe_mode_reason: null, boot_guard_count: 0, watchdog_ok: true, guardian_alive: true, config_error: null }, engine: { kind: 'cgroup_v2_binder', available: true, detail: {} }, frozen: { app_count: 0, proc_count: 0, rss_kb_total: 0, entries: [] }, stats: { freeze_count: 0, unfreeze_count: 0, freeze_fail_count: 0, wake_count_total: 0, wake_by_reason: {}, est_saved_cpu_ms: 0, estimation_note: '估計' }, protection: { root_provider: 'kernelsu', root_inherit_count: 2, root_list_unavailable: false, root_list_error: null, user_whitelist_count: 0, core_protected_count: 18, vendor_protected_count: 12 }, issues: [], monitor: { would_freeze_count: 1 } }); break;
      case 'list-apps': payload = envelope({ filter: 'all', total: apps.length, generated_ts_ms: now, entries: apps }); break;
      case 'list-processes': payload = envelope({ filter: 'all', total: 1, generated_ts_ms: now, entries: [{ package: 'com.example.game', uid: 10234, pid: 12001, process_name: 'com.example.game', oom_score_adj: 950, rss_kb: 8192, frozen: false }] }); break;
      case 'list-candidates': payload = envelope({ query: '', total: 2, source: 'installed_third_party', entries: [
        { package: 'com.example.game', label: 'Game', uid: 10234, app_id: 10234, user_id: 0, installed: true, is_whitelisted: false, is_system: false },
        { package: 'jp.naver.line.android', label: 'jp.naver.line.android', uid: 10236, app_id: 10236, user_id: 0, installed: true, is_whitelisted: false, is_system: false }
      ] }); break;
      case 'export-logs': payload = envelope({ dry_run: false, dir: '/sdcard/Download', path: '/sdcard/Download/itombstone-logs-1.txt', bytes: 1234, events: 2, frozen_apps: 0 }); break;
      case 'list-whitelist': payload = envelope({ custom: [{ package: 'jp.naver.line.android', installed: true, note: '', source: 'user' }], root_inherit: [{ package: 'com.example.rooted', uid: 10235, installed: true, inherit: true, waived: false }], extra_protect: { packages: [], uids: [] }, vendor_waived: [], counts: { custom: 1, root_inherit: 1, uninstalled: 0, uid_only: 0 } }); break;
      case 'get-config': payload = envelope({ settings }); break;
      case 'version': payload = envelope({ name: 'iTombstone Pro', version: '2.0.4', version_code: 20002, build_target: 'musl', daemon_schema_version: 2, rules_version: 3 }); break;
      case 'list-protected': payload = envelope({ readonly: true, counts: { core: 1, vendor: 1, dynamic: 2, root_eco: 1, self: 1, managers: 1 }, core: [{ package: 'com.android.systemui', reason: 'core' }], vendor: [{ prefix: 'com.xiaomi.', reason: 'vendor_prefix' }], root_eco: [], dynamic: ['ime'], managers: [], self_packages: [] }); break;
      default: payload = envelope({ mock: true, cmd });
    }
    setTimeout(() => window[cb](0, payload, ''), 0);
  }
};

for (const file of ['js/i18n.js', 'js/core.js', 'js/update.js', 'js/views/process.js', 'js/views/whitelist.js', 'js/views/settings.js', 'js/app.js']) {
  window.eval(fs.readFileSync(path.join(ROOT, file), 'utf8'));
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const doc = window.document;

// 觸發 boot（scripts 以 eval 載入，DOMContentLoaded 已過）
window.document.dispatchEvent(new window.Event('DOMContentLoaded'));
await sleep(400);

const results = [];
const check = (name, ok, detail) => results.push({ name, ok, detail: detail || '' });

check('boot 無錯誤', errors.length === 0, errors.join(' | '));
const list = doc.getElementById('process-list');
check('進程頁有卡片', list.children.length > 0, 'children=' + list.children.length);
check('系統 App 預設隱藏', !list.textContent.includes('com.android.camera'), list.textContent.slice(0, 60));
check('狀態列引擎', doc.getElementById('sb-engine').textContent.includes('cgroup_v2_binder'));

// 切到白名單
window.IT.app.goPage(1);
await sleep(300);
const wl = doc.getElementById('page-whitelist');
check('白名單頁可見', wl.getAttribute('aria-hidden') === 'false');
check('膠囊移動到第二格', (doc.getElementById('pill').style.left || '').includes('px'), doc.getElementById('pill').style.left);
check('白名單有資料', doc.getElementById('wl-custom').children.length > 0, 'items=' + doc.getElementById('wl-custom').children.length);
check('白名單無頁內錯誤', !doc.querySelector('.page-error'));

const wlSearch = doc.getElementById('wl-search');
wlSearch.value = 'jp';
wlSearch.dispatchEvent(new window.Event('input'));
await sleep(150);
const candidates = doc.getElementById('wl-candidates');
check('未執行的 App 也搜得到', candidates.textContent.includes('jp.naver.line.android'), candidates.textContent.slice(0, 80));

// 切到設定
window.IT.app.goPage(2);
await sleep(400);
const st = doc.getElementById('page-settings');
check('設定頁可見', st.getAttribute('aria-hidden') === 'false');
check('作者已渲染', (doc.getElementById('about-author').textContent || '').trim() === 'zako~', doc.getElementById('about-author').textContent);
check('版本已渲染', (doc.getElementById('about-version').textContent || '').trim() === '2.0.4', doc.getElementById('about-version').textContent);
check('欄位有值（非 —）', doc.getElementById('about-version').textContent !== '—');
check('設定無頁內錯誤', !doc.querySelector('.page-error'), doc.querySelector('.page-error') ? doc.querySelector('.page-error').textContent : '');

// 匯出日誌
const exportInput = doc.getElementById('export-dir');
exportInput.value = '/sdcard/Download';
doc.getElementById('export-run').click();
await sleep(200);
const exportOut = doc.getElementById('export-result').textContent || '';
check('匯出日誌有結果', exportOut.includes('/sdcard/Download/itombstone-logs-1.txt'), exportOut);

// 檢查更新（curl 路徑）
doc.getElementById('update-check').click();
await sleep(300);
const upd = doc.getElementById('update-result').textContent || '';
check('更新檢查有結果', upd.length > 0 && !upd.includes('無法'), upd);

for (const r of results) console.log((r.ok ? 'PASS' : 'FAIL') + '  ' + r.name + (r.detail ? '  [' + r.detail + ']' : ''));
const failed = results.filter((r) => !r.ok).length;
console.log(failed === 0 ? 'SMOKE OK' : 'SMOKE FAILED ' + failed);
process.exit(failed === 0 ? 0 : 1);
