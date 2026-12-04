// Bridge between the page and the Rust backend: gives the page the same window.shelf API the Electron preload used to.
(() => {
  const T = window.__TAURI__;
  if (!T) return;
  const inv = T.core.invoke;
  // Tauri serves custom protocols as http://<scheme>.localhost/ on Windows and <scheme>://localhost/ elsewhere
  window.SHB = /windows/i.test(navigator.userAgent) ? 'http://shelf.localhost/' : 'shelf://localhost/';
  window.shelf = {
    load: () => inv('lib_load'),
    pick: () => inv('lib_pick'),
    removeRoot: r => inv('lib_remove_root', { r }),
    scan: full => inv('lib_scan', { full: !!full }),
    forget: () => inv('lib_forget'),
    cacheCover: (id, url) => inv('cover_cache', { id, url }),
    cacheSpine: (id, url, kind) => inv('spine_cache', { id, url, kind }),
    customArt: (id, kind) => inv('art_custom', { id, kind }),
    resetArt: (id, kind) => inv('art_reset', { id, kind }),
    jfConnect: (server, user, pw) => inv('jf_connect', { server: String(server || ''), user: String(user || ''), pw: String(pw || '') }),
    jfSync: () => inv('jf_sync'),
    jfDisconnect: () => inv('jf_disconnect'),
    spotify: q => inv('open_spotify', { q: String(q || '') }),
    openWeb: (svc, q) => inv('open_web', { svc: String(svc || ''), q: String(q || '') }),
    lyrics: p => inv('lyrics_get', { p: String(p || '') }),
    lyricsOnline: m => inv('lyrics_online', { m: m || {} }),
    clearLyrics: () => inv('lyrics_clear'),
    netJson: url => inv('net_json', { url }),
    saveSettings: s => { inv('settings_save', { s }).catch(() => {}); },
    patchMeta: p => { inv('meta_patch', { p }).catch(() => {}); },
    on: (ch, fn) => { T.event.listen(ch, e => fn(e.payload)); }
  };
  // links go to the real browser (only the app's own destinations), never into a new app window
  window.open = url => { inv('open_url', { url: String(url || '') }).catch(() => {}); return null; };
})();
