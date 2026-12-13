/* 設定頁：語言、模式、寬限時間、智能豁免、外觀、保護牆、診斷、關於（含檢查更新）。 */
(function () {
  const IT = (window.IT = window.IT || {});
  const { el, call, t } = IT.core;

  const ui = { settings: null, shieldLoaded: false, about: null };

  function settingSwitch(id, key) {
    const input = document.getElementById(id);
    if (!input) return;
    input.addEventListener('change', async () => {
      const wanted = input.checked;
      input.disabled = true;
      try {
        await call(['set-config', key, String(wanted)]);
        IT.core.toast(t('common.success'));
      } catch (e) {
        input.checked = !wanted;
        IT.core.toast(t('common.failed', { msg: e.message }), true);
      } finally {
        input.disabled = false;
      }
    });
  }

  function applySettings(settings) {
    // 注意：不能把區域變數取名 `ui`——它會遮蔽模組層的 `ui`，而 `ui.settings = ...`
    // 在宣告前就執行，直接觸發 TDZ 錯誤（實機：Cannot access 'ui' before initialization）。
    ui.settings = settings;
    const uiCfg = settings.ui || {};
    const lang = uiCfg.language || 'auto';
    IT.state.lang = lang;
    IT.i18n.setLang(lang === 'auto' ? IT.i18n.detect() : lang);
    highlight('lang-select', 'lang', lang === 'auto' ? IT.i18n.lang : lang);
    const mode = settings.mode || 'monitor_only';
    highlight('mode-select', 'mode', mode);
    IT.state.mode = mode;
    const glass = uiCfg.liquid_glass !== false;
    IT.state.glass = glass;
    document.body.classList.toggle('glass-off', !glass);
    const glassToggle = document.getElementById('glass-toggle');
    if (glassToggle) glassToggle.checked = glass;

    const range = document.getElementById('grace-range');
    const output = document.getElementById('grace-value');
    const grace = Number(settings.grace_seconds) || 10;
    if (range) range.value = String(grace);
    if (output) output.textContent = grace + 's';

    const se = settings.smart_exemption || {};
    setChecked('se-enabled', se.enabled);
    setChecked('se-audio', se.audio_playing);
    setChecked('se-wake', se.wakelock_held);
    setChecked('se-overlay', se.overlay_or_pip);
    renderModeHint(mode);
  }

  function setChecked(id, value) {
    const input = document.getElementById(id);
    if (input) input.checked = !!value;
  }

  function highlight(containerId, attr, value) {
    const box = document.getElementById(containerId);
    if (!box) return;
    for (const button of box.querySelectorAll('button[data-' + attr + ']')) {
      const on = button.dataset[attr] === value;
      button.classList.toggle('active', on);
      button.setAttribute('aria-selected', String(on));
    }
  }

  function renderModeHint(mode) {
    const hint = document.getElementById('mode-hint');
    if (!hint) return;
    hint.textContent = t(mode === 'active' ? 'mode.hint_active' : mode === 'paused' ? 'mode.hint_paused' : 'mode.hint_monitor');
  }

  async function changeMode(mode) {
    if (mode === 'active') {
      if (!(await IT.core.confirm(t('mode.confirm_active')))) return;
    }
    try {
      const data = await call(['set-mode', mode]);
      IT.state.mode = data.mode_after;
      highlight('mode-select', 'mode', data.mode_after);
      renderModeHint(data.mode_after);
      IT.core.toast(t('common.success'));
      IT.app.refresh(true);
    } catch (e) {
      // E_MODE_REJECTED / E_SAFE_MODE：把原因顯示出來，不要把按鈕留在錯誤狀態。
      IT.core.toast(t('mode.rejected', { reason: e.message }), true);
      highlight('mode-select', 'mode', IT.state.mode);
    }
  }

  async function changeLang(lang) {
    try {
      await call(['set-config', 'ui_language', lang]);
    } catch (e) { /* 失敗仍可切換本地語言 */ }
    try { localStorage.setItem('itomb.lang', lang); } catch (e) {}
    IT.i18n.setLang(lang === 'auto' ? IT.i18n.detect() : lang);
    highlight('lang-select', 'lang', lang === 'auto' ? IT.i18n.lang : lang);
    IT.views.settings.renderTexts();
  }

  async function loadShield() {
    if (ui.shieldLoaded) return;
    const data = await call(['list-protected']);
    ui.shieldLoaded = true;
    const box = document.getElementById('shield-list');
    if (!box) return;
    box.textContent = '';
    for (const entry of data.core || []) {
      const row = el('div', 'item');
      row.appendChild(el('div', 'item-title', '🔒 ' + entry.package));
      box.appendChild(row);
    }
    for (const entry of data.vendor || []) {
      const row = el('div', 'item');
      row.appendChild(el('div', 'item-title', '🔒 ' + entry.prefix + '*'));
      box.appendChild(row);
    }
    for (const manager of data.managers || []) {
      const row = el('div', 'item');
      row.appendChild(el('div', 'item-title', '🛡 ' + manager.package));
      box.appendChild(row);
    }
  }

  async function loadAbout() {
    try {
      const res = await fetch('about.json', { cache: 'no-store' });
      ui.about = await res.json();
    } catch (e) {
      ui.about = null;
    }
    const about = ui.about || {};
    document.getElementById('about-author').textContent = about.author_name || t('about.unset');
    document.getElementById('about-version').textContent = IT.state.version || t('about.unset');
    const desc = document.getElementById('about-desc');
    desc.textContent = about.description || '';
    const link = document.getElementById('about-link');
    if (about.project_url) {
      link.href = about.project_url;
      link.hidden = false;
    }
  }

  async function exportLogs() {
    const input = document.getElementById('export-dir');
    const out = document.getElementById('export-result');
    const button = document.getElementById('export-run');
    if (!input || !out || !button) return;
    const dir = String(input.value || '').trim();
    if (!dir) { IT.core.toast(t('common.failed', { msg: 'dir' }), true); return; }
    button.disabled = true;
    out.hidden = false;
    out.textContent = t('common.processing');
    try {
      const data = await call(['export-logs', dir], { timeoutMs: 20000 });
      out.textContent = t('settings.export_done', { path: data.path }) + ' (' + data.bytes + ' B)';
      IT.core.toast(t('settings.export_done', { path: data.path }));
    } catch (e) {
      out.textContent = t('settings.export_failed', { msg: e.message });
      IT.core.toast(t('settings.export_failed', { msg: e.message }), true);
    } finally {
      button.disabled = false;
    }
  }

  async function showEvents() {
    const out = document.getElementById('diag-output');
    if (!out) return;
    try {
      const data = await call(['events', 'tail', '--lines', '40']);
      out.hidden = false;
      out.textContent = (data.lines || []).map((line) => {
        const when = new Date(line.ts_ms).toLocaleTimeString();
        return when + '  ' + line.action + '  ' + (line.package || '') + '  ' + (line.reason || line.result || '');
      }).join('\n');
    } catch (e) {
      out.hidden = false;
      out.textContent = t('common.failed', { msg: e.message });
    }
  }

  async function copyProbe() {
    try {
      const data = await call(['probe', '--json'], { timeoutMs: 30000 });
      const text = JSON.stringify(data, null, 2);
      if (navigator.clipboard && navigator.clipboard.writeText) await navigator.clipboard.writeText(text);
      const out = document.getElementById('diag-output');
      if (out) { out.hidden = false; out.textContent = text; }
      IT.core.toast(t('common.copied'));
    } catch (e) {
      IT.core.toast(t('common.failed', { msg: e.message }), true);
    }
  }

  async function unfreezeAll() {
    if (!(await IT.core.confirm(t('settings.emergency_unfreeze') + '?'))) return;
    try {
      await call(['unfreeze-all'], { timeoutMs: 20000 });
      IT.core.toast(t('common.success'));
      IT.app.refresh(true);
    } catch (e) {
      IT.core.toast(t('common.failed', { msg: e.message }), true);
    }
  }

  function bind() {
    const langBox = document.getElementById('lang-select');
    if (langBox) langBox.addEventListener('click', (ev) => {
      const button = ev.target.closest('button[data-lang]');
      if (button) changeLang(button.dataset.lang);
    });
    const modeBox = document.getElementById('mode-select');
    if (modeBox) modeBox.addEventListener('click', (ev) => {
      const button = ev.target.closest('button[data-mode]');
      if (button) changeMode(button.dataset.mode);
    });
    const range = document.getElementById('grace-range');
    let timer = null;
    if (range) range.addEventListener('input', () => {
      document.getElementById('grace-value').textContent = range.value + 's';
      clearTimeout(timer);
      timer = setTimeout(async () => {
        try { await call(['set-config', 'grace_seconds', range.value]); }
        catch (e) { IT.core.toast(t('common.failed', { msg: e.message }), true); }
      }, 500);
    });
    settingSwitch('se-enabled', 'smart_exemption_enabled');
    settingSwitch('se-audio', 'smart_exemption_audio');
    settingSwitch('se-wake', 'smart_exemption_wakelock');
    settingSwitch('se-overlay', 'smart_exemption_overlay');
    const glass = document.getElementById('glass-toggle');
    if (glass) glass.addEventListener('change', async () => {
      document.body.classList.toggle('glass-off', !glass.checked);
      try { await call(['set-config', 'liquid_glass', String(glass.checked)]); }
      catch (e) { IT.core.toast(t('common.failed', { msg: e.message }), true); }
    });
    const shieldToggle = document.getElementById('shield-toggle');
    if (shieldToggle) shieldToggle.addEventListener('click', async () => {
      const body = document.getElementById('shield-body');
      const open = body.hidden;
      body.hidden = !open;
      shieldToggle.setAttribute('aria-expanded', String(open));
      if (open) await loadShield().catch(() => {});
    });
    document.getElementById('update-check').addEventListener('click', () => IT.update.check());

    for (const button of document.querySelectorAll('[data-export-dir]')) {
      button.addEventListener('click', () => {
        const input = document.getElementById('export-dir');
        if (input) input.value = button.dataset.exportDir;
      });
    }
    const exportRun = document.getElementById('export-run');
    if (exportRun) exportRun.addEventListener('click', exportLogs);
    document.getElementById('diag-events').addEventListener('click', showEvents);
    document.getElementById('diag-probe').addEventListener('click', copyProbe);
    document.getElementById('diag-unfreeze').addEventListener('click', unfreezeAll);
  }

  async function load() {
    try {
      const data = await call(['get-config']);
      applySettings(data.settings || {});
      await loadAbout();
    } catch (e) {
      const card = document.getElementById('about-card');
      if (card) {
        let box = card.querySelector('.load-error');
        if (!box) {
          box = el('p', 'banner error load-error', '');
          card.appendChild(box);
        }
        box.textContent = IT.core.t('common.failed', { msg: e.message });
      }
      throw e;
    }
  }

  IT.views = IT.views || {};
  IT.views.settings = {
    bind,
    load,
    renderTexts() { if (ui.settings) applySettings(ui.settings); }
  };
})();
