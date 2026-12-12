/* 內建檢查更新：只有使用者按下按鈕才會連網（GitHub Releases API）。
   隱私：請求會離開裝置，因此不在背景自動執行；失敗一律降級成提示。 */
(function () {
  const IT = (window.IT = window.IT || {});
  const REPO = 'hx358273-a11y/--ios-Pseudo-iOS-Tombstone-Mechanism';
  const API = 'https://api.github.com/repos/' + REPO + '/releases/latest';
  const RELEASES = 'https://github.com/' + REPO + '/releases';

  function parseVersion(text) {
    const m = String(text || '').trim().replace(/^v/i, '').match(/^(\d+)\.(\d+)\.(\d+)/);
    if (!m) return null;
    return [Number(m[1]), Number(m[2]), Number(m[3])];
  }

  function compare(a, b) {
    for (let i = 0; i < 3; i++) {
      if ((a[i] || 0) !== (b[i] || 0)) return (a[i] || 0) > (b[i] || 0) ? 1 : -1;
    }
    return 0;
  }

  async function check() {
    const t = IT.i18n.t;
    const out = document.getElementById('update-result');
    const button = document.getElementById('update-check');
    if (!out || !button) return;
    out.hidden = false;
    out.textContent = t('update.checking');
    button.disabled = true;
    try {
      const res = await fetch(API, { headers: { Accept: 'application/vnd.github+json' }, cache: 'no-store' });
      if (!res.ok) throw new Error('http ' + res.status);
      const data = await res.json();
      const latest = parseVersion(data.tag_name || data.name);
      const current = parseVersion(IT.state.version || '0.0.0');
      if (!latest) throw new Error('bad tag');
      if (!current || compare(latest, current) > 0) {
        out.textContent = t('update.available', { v: data.tag_name || latest.join('.'), cur: IT.state.version });
        IT.core.toast(t('update.available', { v: data.tag_name || latest.join('.'), cur: IT.state.version }));
        out.dataset.url = data.html_url || RELEASES;
      } else {
        out.textContent = t('update.latest', { v: IT.state.version });
        out.dataset.url = RELEASES;
      }
    } catch (e) {
      out.textContent = t('update.failed');
    } finally {
      button.disabled = false;
    }
  }

  IT.update = { check, repo: REPO, releases: RELEASES };
})();
