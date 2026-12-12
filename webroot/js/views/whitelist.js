/* 白名單頁：候選清單（已安裝、未列入）＋三個區塊（自訂／Root 繼承／未安裝）。 */
(function () {
  const IT = (window.IT = window.IT || {});
  const { el, call, t } = IT.core;

  const ui = { data: null, apps: [], search: '', busy: false };

  function installedThirdParty() {
    return (ui.apps || []).filter((app) => !app.is_whitelisted);
  }

  function renderCandidates() {
    const box = document.getElementById('wl-candidates');
    if (!box) return;
    box.textContent = '';
    const needle = ui.search.toLowerCase();
    const list = installedThirdParty().filter((app) => {
      if (!needle) return true;
      return (app.package + ' ' + (app.label || '')).toLowerCase().includes(needle);
    }).slice(0, 40);
    for (const app of list) {
      const item = el('div', 'item');
      const row = el('div', 'item-row');
      const main = el('div', 'item-main');
      main.appendChild(el('div', 'item-title', app.label || app.package));
      main.appendChild(el('div', 'item-sub', app.package));
      row.appendChild(main);
      const add = el('button', 'btn', t('whitelist.add'));
      add.addEventListener('click', () => toggle(app.package, add));
      row.appendChild(add);
      item.appendChild(row);
      box.appendChild(item);
    }
    if (!list.length) box.appendChild(el('p', 'empty', t('whitelist.empty')));
  }

  async function toggle(pkg, button) {
    if (button) button.disabled = true;
    try {
      await call(['toggle-whitelist', pkg]);
      IT.core.toast(t('common.success'));
      await refresh();
      IT.app.refreshList();
    } catch (e) {
      IT.core.toast(t('common.failed', { msg: e.message }), true);
    } finally {
      if (button) button.disabled = false;
    }
  }

  function renderCustom() {
    const box = document.getElementById('wl-custom');
    if (!box) return;
    box.textContent = '';
    const items = (ui.data && ui.data.custom) || [];
    if (!items.length) { box.appendChild(el('p', 'empty', t('whitelist.empty'))); return; }
    for (const entry of items) {
      const item = el('div', 'item');
      const row = el('div', 'item-row');
      const main = el('div', 'item-main');
      main.appendChild(el('div', 'item-title', entry.package));
      main.appendChild(el('div', 'item-sub', entry.installed ? t('src.user_whitelist') : t('whitelist.uninstalled_section')));
      row.appendChild(main);
      const remove = el('button', 'btn ghost', t('whitelist.remove'));
      remove.addEventListener('click', async () => {
        remove.disabled = true;
        try {
          await call(['toggle-whitelist', entry.package]);
          IT.core.toast(t('whitelist.removed_undo', { pkg: entry.package }));
          await refresh();
          IT.app.refreshList();
        } catch (e) {
          IT.core.toast(t('common.failed', { msg: e.message }), true);
          remove.disabled = false;
        }
      });
      row.appendChild(remove);
      item.appendChild(row);
      box.appendChild(item);
    }
  }

  function renderRoot() {
    const box = document.getElementById('wl-root');
    if (!box) return;
    box.textContent = '';
    const items = (ui.data && ui.data.root_inherit) || [];
    if (!items.length) { box.appendChild(el('p', 'empty', t('whitelist.empty'))); return; }
    for (const entry of items) {
      const item = el('div', 'item');
      const row = el('div', 'item-row');
      const main = el('div', 'item-main');
      main.appendChild(el('div', 'item-title', entry.package));
      main.appendChild(el('div', 'item-sub', 'uid ' + entry.uid + (entry.installed ? '' : ' · ' + t('whitelist.uninstalled_section'))));
      row.appendChild(main);
      const label = el('label', 'switch');
      const input = document.createElement('input');
      input.type = 'checkbox';
      input.checked = entry.inherit !== false;
      input.addEventListener('change', async () => {
        if (!input.checked && !window.confirm(t('whitelist.risk'))) {
          input.checked = true;
          return;
        }
        try {
          await call(['toggle-root-inherit', entry.package, String(input.checked)]);
          IT.core.toast(t('common.success'));
        } catch (e) {
          input.checked = !input.checked;
          IT.core.toast(t('common.failed', { msg: e.message }), true);
        }
      });
      label.appendChild(input);
      label.appendChild(el('span', '', t('whitelist.release_inherit')));
      row.appendChild(label);
      item.appendChild(row);
      box.appendChild(item);
    }
  }

  function renderUninstalled() {
    const box = document.getElementById('wl-uninstalled');
    if (!box) return;
    box.textContent = '';
    const items = ((ui.data && ui.data.custom) || []).filter((entry) => !entry.installed);
    if (!items.length) { box.appendChild(el('p', 'empty', t('whitelist.empty'))); return; }
    for (const entry of items) {
      const item = el('div', 'item');
      const row = el('div', 'item-row');
      const main = el('div', 'item-main');
      main.appendChild(el('div', 'item-title', entry.package));
      row.appendChild(main);
      const remove = el('button', 'btn ghost', t('whitelist.remove'));
      remove.addEventListener('click', async () => {
        await call(['toggle-whitelist', entry.package]).catch(() => {});
        await refresh();
      });
      row.appendChild(remove);
      item.appendChild(row);
      box.appendChild(item);
    }
  }

  async function refresh() {
    try {
      return await load();
    } catch (e) {
      const box = document.getElementById('wl-custom');
      if (box) { box.textContent = ''; box.appendChild(el('p', 'empty', IT.core.t('common.failed', { msg: e.message }))); }
      throw e;
    }
  }

  async function load() {
    const [data, apps] = await Promise.all([
      call(['list-whitelist']),
      call(['list-apps'])
    ]);
    ui.data = data;
    ui.apps = apps.entries || [];
    const total = document.getElementById('wl-total');
    if (total) total.textContent = t('whitelist.total', { n: (data && data.counts && data.counts.custom) || 0 });
    renderCandidates();
    renderCustom();
    renderRoot();
    renderUninstalled();
    return ui.data;
  }

  async function addManual() {
    const input = document.getElementById('wl-manual-input');
    if (!input) return;
    const pkg = String(input.value || '').trim();
    if (!/^[A-Za-z0-9_.]+$/.test(pkg)) {
      IT.core.toast(t('common.failed', { msg: 'invalid package' }), true);
      return;
    }
    const installed = (ui.apps || []).some((app) => app.package === pkg);
    if (!installed && !window.confirm(t('whitelist.not_installed_confirm', { pkg }))) return;
    try {
      await call(['toggle-whitelist', pkg]);
      input.value = '';
      IT.core.toast(t('common.success'));
      await refresh();
      IT.app.refreshList();
    } catch (e) {
      IT.core.toast(t('common.failed', { msg: e.message }), true);
    }
  }

  IT.views = IT.views || {};
  IT.views.whitelist = {
    refresh,
    addManual,
    setSearch(text) {
      ui.search = String(text || '').trim();
      renderCandidates();
    }
  };
})();
