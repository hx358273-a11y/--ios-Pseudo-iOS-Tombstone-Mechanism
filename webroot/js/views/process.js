/* 進程頁：兩種檢視（依 App／扁平）＋搜尋＋篩選＋展開進程表。 */
(function () {
  const IT = (window.IT = window.IT || {});
  const { el, call, fmtBytesKB, fmtDuration, t } = IT.core;

  const ui = {
    view: 'grouped', filter: 'all', search: '', limit: 50, showSystem: false,
    expanded: new Set(), apps: [], procs: []
  };

  // 系統/核心保護的 App 預設不再列出（實機上整頁都是 com.android.*）。
  const SYSTEM_SOURCES = new Set([
    'system_flag', 'system_path', 'protected_core_list', 'protected_vendor',
    'vendor_prefix', 'dynamic_role'
  ]);

  function isSystemApp(app) {
    const sources = app.protection_sources || [];
    return sources.some((source) => SYSTEM_SOURCES.has(source));
  }

  const STATE_TAG = {
    frozen: ['process.tag_frozen', 'frozen'],
    grace_countdown: ['process.tag_grace', 'grace'],
    freezing: ['process.tag_frozen', 'frozen'],
    would_freeze: ['process.tag_monitor', 'monitor'],
    running_bg: ['process.tag_bg', 'bg'],
    foreground: ['process.tag_fg', 'fg'],
    exempt_active: ['process.tag_exempt', 'exempt'],
    backoff: ['process.tag_backoff', 'backoff'],
    cooldown: ['process.tag_bg', 'bg'],
    unknown: ['state.unknown', 'bg']
  };

  function stateTag(app) {
    const key = app.state;
    const info = STATE_TAG[key];
    if (!info) {
      const label = t('state.' + key);
      return el('span', 'tag', label);
    }
    return el('span', 'tag ' + info[1], t(info[0]));
  }

  function matches(app) {
    if (!ui.showSystem && isSystemApp(app)) return false;
    if (ui.search) {
      const needle = ui.search.toLowerCase();
      const hay = (app.package + ' ' + (app.label || '')).toLowerCase();
      if (!hay.includes(needle)) return false;
    }
    switch (ui.filter) {
      case 'frozen': return app.state === 'frozen';
      case 'grace': return app.state === 'grace_countdown' || app.state === 'freezing';
      case 'bg': return app.state === 'running_bg' || app.state === 'cooldown';
      case 'fg': return app.state === 'foreground';
      default: return true;
    }
  }

  function actionButton(label, cls, onClick) {
    const button = el('button', 'btn ghost ' + (cls || ''), label);
    button.addEventListener('click', async (ev) => {
      ev.stopPropagation();
      button.disabled = true;
      try { await onClick(); } finally { button.disabled = false; }
    });
    return button;
  }

  function renderApp(app) {
    const item = el('div', 'item' + (app.state === 'frozen' ? ' frozen' : ''));
    const row = el('div', 'item-row');
    const main = el('div', 'item-main');
    main.appendChild(el('div', 'item-title', app.label || app.package));
    const sub = el('div', 'item-sub', app.package + ' · uid ' + app.uid + ' · ' + app.process_count + ' 進程');
    main.appendChild(sub);

    const tags = el('div', 'tags');
    tags.appendChild(stateTag(app));
    for (const source of app.protection_sources || []) {
      tags.appendChild(el('span', 'tag', t('src.' + source)));
    }
    if (app.wake_count_24h) tags.appendChild(el('span', 'tag', '↯ ' + app.wake_count_24h));
    if (app.state === 'grace_countdown' && app.grace_remaining_ms != null) {
      tags.appendChild(el('span', 'tag grace', fmtDuration(app.grace_remaining_ms)));
    }
    if (app.state === 'frozen') {
      tags.appendChild(el('span', 'tag frozen', fmtDuration(app.frozen_duration_ms)));
    }
    tags.appendChild(el('span', 'tag', fmtBytesKB(app.rss_kb_total)));
    main.appendChild(tags);

    row.appendChild(main);

    const actions = el('div', 'row');
    if (app.state === 'frozen') {
      actions.appendChild(actionButton(t('process.unfreeze'), '', async () => {
        await call(['unfreeze', app.package]);
        IT.core.toast(t('common.success'));
        IT.app.refresh(true);
      }));
    }
    if (app.is_whitelisted) {
      actions.appendChild(actionButton(t('process.remove_whitelist'), '', async () => {
        await call(['toggle-whitelist', app.package]);
        IT.core.toast(t('common.success'));
        IT.app.refresh(true);
      }));
    } else {
      actions.appendChild(actionButton(t('process.add_whitelist'), '', async () => {
        await call(['toggle-whitelist', app.package]);
        IT.core.toast(t('common.success'));
        IT.app.refresh(true);
      }));
    }
    row.appendChild(actions);
    item.appendChild(row);

    const isOpen = ui.expanded.has(app.package);
    item.addEventListener('click', () => {
      if (isOpen) ui.expanded.delete(app.package); else ui.expanded.add(app.package);
      IT.views.process.render(ui.apps, ui.procs);
    });
    if (isOpen && app.processes && app.processes.length) {
      const box = el('div', 'procs');
      const head = el('div', 'proc');
      for (const key of ['process.proc_pid', 'process.proc_name', 'process.proc_adj', 'process.proc_rss', 'process.proc_frozen']) {
        head.appendChild(el('span', '', t(key)));
      }
      box.appendChild(head);
      for (const proc of app.processes) {
        const line = el('div', 'proc');
        line.appendChild(el('span', '', String(proc.pid)));
        line.appendChild(el('span', '', proc.process_name || '—'));
        line.appendChild(el('span', '', String(proc.oom_score_adj)));
        line.appendChild(el('span', '', fmtBytesKB(proc.rss_kb)));
        line.appendChild(el('span', '', proc.frozen ? '✓' : '—'));
        box.appendChild(line);
      }
      item.appendChild(box);
    }
    return item;
  }

  function renderFlat(procs) {
    const list = document.getElementById('process-list');
    for (const proc of procs) {
      const item = el('div', 'item' + (proc.frozen ? ' frozen' : ''));
      const row = el('div', 'item-row');
      const main = el('div', 'item-main');
      main.appendChild(el('div', 'item-title', proc.process_name || proc.package));
      main.appendChild(el('div', 'item-sub', proc.package + ' · pid ' + proc.pid + ' · adj ' + proc.oom_score_adj + ' · ' + fmtBytesKB(proc.rss_kb)));
      row.appendChild(main);
      if (proc.frozen) row.appendChild(el('span', 'tag frozen', t('process.tag_frozen')));
      item.appendChild(row);
      list.appendChild(item);
    }
  }

  /* 分頁（規格要求：清單可能上百筆，必須虛擬捲動或分頁；這裡用 50 筆分頁） */
  function appendMore(total) {
    if (total <= ui.limit) return;
    const list = document.getElementById('process-list');
    if (!list) return;
    const button = el('button', 'btn ghost', '載入更多（' + (total - ui.limit) + '）');
    button.addEventListener('click', () => {
      ui.limit += 50;
      render();
    });
    const wrap = el('div', 'row', null);
    wrap.style.justifyContent = 'center';
    wrap.appendChild(button);
    list.appendChild(wrap);
  }

  function render(apps, procs) {
    if (Array.isArray(apps)) ui.apps = apps;
    if (Array.isArray(procs)) ui.procs = procs;
    const list = document.getElementById('process-list');
    const empty = document.getElementById('process-empty');
    if (!list) return;
    list.textContent = '';
    if (ui.view === 'flat') {
      const filtered = ui.procs.filter((p) => {
        if (ui.filter === 'frozen' && !p.frozen) return false;
        if (ui.search) {
          const hay = (p.package + ' ' + (p.process_name || '')).toLowerCase();
          if (!hay.includes(ui.search.toLowerCase())) return false;
        }
        return true;
      });
      renderFlat(filtered.slice(0, ui.limit));
      empty.hidden = filtered.length > 0;
      appendMore(filtered.length);
      return;
    }
    const filtered = ui.apps.filter(matches);
    for (const app of filtered.slice(0, ui.limit)) list.appendChild(renderApp(app));
    empty.hidden = filtered.length > 0;
    appendMore(filtered.length);
  }

  IT.views = IT.views || {};
  IT.views.process = {
    render,
    state: ui,
    setView(view) {
      ui.view = view === 'flat' ? 'flat' : 'grouped';
      for (const button of document.querySelectorAll('#page-process .seg[data-view]')) {
        const on = button.dataset.view === ui.view;
        button.classList.toggle('active', on);
        button.setAttribute('aria-selected', String(on));
      }
      render();
      IT.app.refresh(true);
    },
    setFilter(filter) {
      ui.filter = filter;
      ui.limit = 50;
      for (const chip of document.querySelectorAll('#process-filters .chip')) {
        chip.classList.toggle('active', chip.dataset.filter === filter);
      }
      render();
    },
    setShowSystem(on) {
      ui.showSystem = !!on;
      ui.limit = 50;
      render();
    },
    setSearch(text) {
      ui.search = String(text || '').trim();
      ui.limit = 50;
      render();
    }
  };
})();
