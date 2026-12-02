// Install before routers, third-party modules, and recording initialize.
(() => {
  function consumeFragment() {
    if (!location.hash.startsWith('#_smi=')) return;
    const fragment = location.hash.slice(6);
    const clean = new URL(location.href);
    clean.hash = '';
    clean.searchParams.delete('_smi_reload');
    window.__submilliFilmGrant = '';
    try {
      history.replaceState(history.state, '', clean.pathname + clean.search);
      if (/^[A-Za-z0-9_-]{43}$/.test(fragment)) window.__submilliFilmGrant = fragment;
    } catch { /* An unremoved fragment must never be exchanged or recorded. */ }
    try { sessionStorage.setItem('submilli.film-handoff.pending', '1'); } catch {}
  }
  consumeFragment();
  window.addEventListener('hashchange', event => {
    if (!location.hash.startsWith('#_smi=')) return;
    event.stopImmediatePropagation();
    consumeFragment();
    // A link pasted on the current route can be a same-document navigation. Move
    // it through the normal clean startup without storing the grant between pages.
    const next = new URL(location.href);
    next.searchParams.set('_smi_reload', '1');
    next.hash = '_smi=' + window.__submilliFilmGrant;
    location.replace(next.href);
  }, true);
})();
