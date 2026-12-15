/* 組裝：導覽、輪詢、狀態列、橫幅、事件綁定。
   輪詢只在頁面可見時進行（visibilitychange 暫停），清單用 textContent 差異更新。 */
(function () {
  const IT = (window.IT = window.IT || {});
  const { call, t } = IT.core;

  const pages = ['process', 'whitelist', 'settings'];
  let current = 0;
  let timer = null;
  let lastStatus = null;
  let busy = false;

  /* ------------------------------------------------------------ 導覽 --- */
  function goPage(index, silent) {
    current = Math.max(0, Math.min(pages.length - 1, index));
    const track = document.getElementById('track');
    track.style.transform = 'translate3d(' + (-100 / 3 * current) + '%,0,0)';
    // 不要用 hidden（display:none）切換：.track 是 flex，隱藏任一頁會讓版面塌陷，
    // 剩下的頁面只佔 1/3 寬，看起來就是「空白頁」。改用 aria-hidden + 位移。
    for (const page of document.querySelectorAll('.page')) {
      const active = page.dataset.page === pages[current];
      page.hidden = false;
      page.setAttribute('aria-hidden', String(!active));
    }
    movePill(current, true);
    for (const tab of document.querySelectorAll('#nav .tab')) {
      const on = tab.dataset.page === pages[current];
      tab.classList.toggle('active', on);
      tab.setAttribute('aria-selected', String(on));
    }
    if (!silent) refresh(true);
  }

  /* 膠囊位置：用像素（才能在拖曳時連續移動），left = 4 + index * 段寬。 */
  function movePill(index, animate) {
    const nav = document.getElementById('nav');
    const pill = document.getElementById('pill');
    if (!nav || !pill) return;
    const seg = nav.clientWidth / 3;
    pill.style.transition = animate ? '' : 'none';
    pill.style.left = (4 + index * seg) + 'px';
    if (!animate) {
      // 下一幀還原 transition，避免之後的動畫被永久關掉。
      requestAnimationFrame(() => { pill.style.transition = ''; });
    }
  }

  /* 膠囊拖曳：按住左右拖，放手後吸附到最近的頁面。 */
  function bindPillDrag() {
    const nav = document.getElementById('nav');
    const pill = document.getElementById('pill');
    if (!nav || !pill) return;
    let drag = null;
    let suppressClickUntil = 0;

    nav.addEventListener('pointerdown', (ev) => {
      const rect = nav.getBoundingClientRect();
      const seg = rect.width / 3;
      drag = {
        pointerId: ev.pointerId,
        startX: ev.clientX,
        seg,
        base: current * seg,
        width: rect.width,
        moved: false,
        x: 4 + current * seg
      };
      pill.style.transition = 'none';
      if (nav.setPointerCapture) {
        try { nav.setPointerCapture(ev.pointerId); } catch (e) { /* 舊 WebView */ }
      }
    });

    nav.addEventListener('pointermove', (ev) => {
      if (!drag || ev.pointerId !== drag.pointerId) return;
      const dx = ev.clientX - drag.startX;
      const minX = 4;
      const maxX = 4 + drag.width - drag.seg;
      drag.x = Math.max(minX, Math.min(maxX, 4 + drag.base + dx));
      if (Math.abs(dx) > 6) drag.moved = true;
      pill.style.left = drag.x + 'px';
    });

    const finish = (ev) => {
      if (!drag) return;
      const moved = drag.moved;
      const index = Math.max(0, Math.min(2, Math.round((drag.x - 4) / drag.seg)));
      drag = null;
      if (moved) suppressClickUntil = Date.now() + 300;
      if (index !== current) goPage(index);
      else movePill(current, true);
      if (ev && ev.pointerId !== undefined && nav.releasePointerCapture) {
        try { nav.releasePointerCapture(ev.pointerId); } catch (e) { /* ignore */ }
      }
    };
    nav.addEventListener('pointerup', finish);
    nav.addEventListener('pointercancel', finish);

    // 拖曳後放開會補一個 click，要吞掉，否則會多切一次頁。
    nav.addEventListener('click', (ev) => {
      if (Date.now() < suppressClickUntil) {
        ev.stopPropagation();
        ev.preventDefault();
        suppressClickUntil = 0;
      }
    }, true);
  }

  /* ---------------------------------------------------------- 狀態列 --- */
  function renderBanners(status) {
    const box = document.getElementById('banners');
    if (!box) return;
    box.textContent = '';
    const issues = (status && status.issues) || [];
    const daemon = (status && status.daemon) || {};
    const add = (text, isError) => {
      const banner = document.createElement('div');
      banner.className = 'banner' + (isError ? ' error' : '');
      banner.textContent = text;
      box.appendChild(banner);
    };
    if (daemon.safe_mode) {
      add(t('banner.safe_mode', { reason: daemon.safe_mode_reason || '—' }), true);
      const clear = document.createElement('button');
      clear.className = 'btn ghost';
      clear.textContent = t('banner.clear_safe_mode');
      clear.addEventListener('click', async () => {
        clear.disabled = true;
        try {
          await call(['reset-safe-mode']);
          IT.core.toast(t('common.success'));
          await refresh(true);
        } catch (e) {
          IT.core.toast(t('common.failed', { msg: e.message }), true);
          clear.disabled = false;
        }
      });
      const last = box.lastElementChild;
      if (last && last.classList.contains('banner')) last.appendChild(clear);
    }
    for (const issue of issues) {
      if (issue.code === 'root_list_unavailable') add(t('banner.root_list_unavailable'), true);
      else if (issue.code === 'oem_freezer_conflict') add(t('banner.oem_conflict'), false);
      else if (issue.code === 'safe_mode') add(t('banner.safe_mode', { reason: issue.message }), true);
    }
    if (daemon.mode === 'monitor_only') add(t('banner.monitor'), false);
    // 橫幅現在在 .viewport 的正常流裡（flex 欄），不需要再換算 padding。
  }

  function renderStatus(status) {
    lastStatus = status;
    IT.state.status = status;
    const daemon = status && status.daemon;
    if (!daemon) {
      // 後端回應形狀不符時，不要把整頁炸掉：顯示「—」並回報。
      const modeEl = document.getElementById('sb-mode');
      if (modeEl) { modeEl.textContent = '—'; modeEl.dataset.mode = ''; }
      const engineEl = document.getElementById('sb-engine');
      if (engineEl) engineEl.textContent = t('common.failed', { msg: 'status' });
      return;
    }
    IT.state.mode = daemon.mode;
    const modeText = t('mode.' + (status.daemon.mode === 'monitor_only' ? 'monitor' : status.daemon.mode));
    const modeEl = document.getElementById('sb-mode');
    modeEl.textContent = modeText;
    modeEl.dataset.mode = status.daemon.mode;
    document.getElementById('sb-engine').textContent = t('status.engine', { v: status.engine.kind });
    document.getElementById('sb-frozen').textContent = t('status.frozen', { n: status.frozen.app_count });
    renderBanners(status);
  }

  /* ---------------------------------------------------------- 資料抓取 --- */
  async function loadStatus() {
    const status = await call(['status']);
    renderStatus(status);
    return status;
  }

  async function loadList() {
    const view = IT.views.process.state.view;
    if (view === 'flat') {
      const data = await call(['list-processes', '--filter', 'all']);
      IT.views.process.render(null, data.entries || []);
    } else {
      const data = await call(['list-apps', '--filter', 'all']);
      IT.views.process.render(data.entries || [], null);
    }
  }

  async function loadPageData() {
    if (pages[current] === 'process') {
      await Promise.all([loadStatus(), loadList()]);
    } else if (pages[current] === 'whitelist') {
      await IT.views.whitelist.refresh();
    } else if (pages[current] === 'settings') {
      await IT.views.settings.load();
    }
  }

  async function refresh(force) {
    if (busy && !force) return;
    if (document.hidden) return;
    busy = true;
    try {
      await loadPageData();
    } catch (e) {
      // 單頁失敗不應讓整個 WebUI 變空白：在該頁顯示原因。
      const page = document.querySelector('.page[aria-hidden="false"]');
      if (page && !page.querySelector('.page-error')) {
        const box = document.createElement('p');
        box.className = 'banner error page-error';
        box.textContent = t('common.failed', { msg: e.message });
        page.appendChild(box);
      }
      IT.core.toast(t('common.failed', { msg: e.message }), true);
    } finally {
      busy = false;
    }
  }

  function loop() {
    clearTimeout(timer);
    const interval = pages[current] === 'process' ? 1500 : 3000;
    timer = setTimeout(async () => {
      await refresh();
      loop();
    }, interval);
  }

  /* ------------------------------------------------------------ 綁定 --- */
  function bindNav() {
    document.getElementById('nav').addEventListener('click', (ev) => {
      const tab = ev.target.closest('.tab');
      if (!tab) return;
      goPage(pages.indexOf(tab.dataset.page));
    });
    // 導覽列的鏡面高光（rAF 節流）
    const nav = document.getElementById('nav');
    let raf = 0;
    const track = (ev) => {
      if (raf) return;
      raf = requestAnimationFrame(() => {
        raf = 0;
        const rect = nav.getBoundingClientRect();
        nav.style.setProperty('--gx', ((ev.clientX - rect.left) / rect.width * 100).toFixed(1) + '%');
        nav.style.setProperty('--gy', ((ev.clientY - rect.top) / rect.height * 100).toFixed(1) + '%');
      });
    };
    nav.addEventListener('pointerdown', track);
    nav.addEventListener('pointermove', (ev) => { if (!ev.buttons) track(ev); });

    const search = document.getElementById('process-search');
    search.addEventListener('input', () => IT.views.process.setSearch(search.value));
    document.getElementById('process-filters').addEventListener('click', (ev) => {
      const chip = ev.target.closest('.chip');
      if (!chip) return;
      if (chip.dataset.toggle === 'system') {
        const on = chip.getAttribute('aria-pressed') !== 'true';
        chip.setAttribute('aria-pressed', String(on));
        chip.classList.toggle('active', on);
        IT.views.process.setShowSystem(on);
        return;
      }
      if (chip.dataset.filter) IT.views.process.setFilter(chip.dataset.filter);
    });
    for (const seg of document.querySelectorAll('#page-process .seg[data-view]')) {
      seg.addEventListener('click', () => IT.views.process.setView(seg.dataset.view));
    }
    document.getElementById('sb-refresh').addEventListener('click', () => refresh(true));

    const wlSearch = document.getElementById('wl-search');
    if (wlSearch) wlSearch.addEventListener('input', () => IT.views.whitelist.setSearch(wlSearch.value));
    const manualToggle = document.getElementById('wl-manual-toggle');
    if (manualToggle) manualToggle.addEventListener('click', () => {
      const box = document.getElementById('wl-manual');
      box.hidden = !box.hidden;
      if (!box.hidden) document.getElementById('wl-manual-input').focus();
    });
    const manualAdd = document.getElementById('wl-manual-add');
    if (manualAdd) manualAdd.addEventListener('click', () => IT.views.whitelist.addManual());
    document.addEventListener('visibilitychange', () => { if (!document.hidden) refresh(true); });
  }

  /* ---------------------------------------------------------- 啟動 --- */
  // 任何未捕捉的錯誤都在畫面上留痕，避免「空白頁」沒有線索。
  window.addEventListener('error', (ev) => {
    IT.core.toast('JS: ' + (ev.message || 'unknown'), true);
  });
  window.addEventListener('unhandledrejection', (ev) => {
    const reason = ev.reason && ev.reason.message ? ev.reason.message : String(ev.reason);
    IT.core.toast('Promise: ' + reason, true);
  });

  async function boot() {
    let savedLang = 'auto';
    try { savedLang = localStorage.getItem('itomb.lang') || 'auto'; } catch (e) {}
    const detected = savedLang === 'auto' ? IT.i18n.detect() : savedLang;
    IT.i18n.setLang(detected);

    // 版本號（給關於卡片與更新檢查用）。
    try {
      const version = await call(['version']);
      IT.state.version = version.version || '';
    } catch (e) { IT.state.version = '2.0.0'; }

    IT.views.settings.bind();
    bindNav();
    bindPillDrag();
    window.addEventListener('resize', () => movePill(current, false));
    goPage(0, true);
    await refresh(true);
    document.body.classList.remove('booting');
    loop();
  }

  IT.app = { boot, refresh, refreshList: () => refresh(true), goPage, get status() { return lastStatus; } };
  document.addEventListener('DOMContentLoaded', () => {
    boot().catch((e) => {
      IT.core.toast(String(e && e.message ? e.message : e), true);
      document.body.classList.remove('booting');
    });
  });
})();
