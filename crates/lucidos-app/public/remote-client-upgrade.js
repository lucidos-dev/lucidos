window.lucidosRemoteClientReady = (async function () {
  var originRetirementKey = 'lucidos-remote-client-retired-v1';
  var retired = false;
  try {
    var ordinaryPicker = location.pathname === '/~/' && !new URLSearchParams(location.search).has('pick');
    retired = ordinaryPicker && localStorage.getItem(originRetirementKey) === '1';
    if (!retired) localStorage.removeItem(originRetirementKey);
  } catch (e) {}

  function writeSessionCookie() {
    document.cookie = 'lucidos-remote-client=1; Path=/; SameSite=Strict' + (location.protocol === 'https:' ? '; Secure' : '');
  }
  if (retired) {
    if (!/(?:^|;\s*)lucidos-remote-client=1(?:;|$)/.test(document.cookie)) writeSessionCookie();
    window.lucidosRemoteClientMigrated = true;
    return;
  }
  function remotePath(url) {
    var parsed = new URL(url, location.origin);
    return parsed.origin === location.origin && /^\/[a-z0-9](?:[a-z0-9-]*[a-z0-9])?@[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\//.test(parsed.pathname);
  }
  function trustedWorker(registration) {
    var workers = [registration.active, registration.waiting, registration.installing].filter(Boolean);
    return workers.length > 0 && workers.every(function (worker) {
      var script = new URL(worker.scriptURL);
      var workspace = script.searchParams.get('workspace');
      return script.origin === location.origin && script.pathname === '/~/sw.js'
        && workspace === new URL(registration.scope).pathname.slice(1, -1);
    });
  }
  if ('serviceWorker' in navigator) {
    var registrations = await navigator.serviceWorker.getRegistrations();
    for (var registration of registrations) {
      if (remotePath(registration.scope) && !trustedWorker(registration) && !await registration.unregister()) {
        var remaining = await navigator.serviceWorker.getRegistrations();
        if (remaining.some(function (item) { return item.scope === registration.scope; })) {
          throw new Error('Could not retire the old remote workspace worker. Close remote workspace tabs and retry.');
        }
      }
    }
  }
  if (typeof caches !== 'undefined') {
    for (var name of await caches.keys()) {
      var cache = await caches.open(name);
      for (var request of await cache.keys()) {
        if (remotePath(request.url) && !await cache.delete(request) && await cache.match(request)) {
          throw new Error('Could not retire an old remote workspace cache. Retry from the workspace picker.');
        }
      }
    }
  }
  writeSessionCookie();
  try { localStorage.setItem(originRetirementKey, '1'); } catch (e) {}
})();
window.lucidosRemoteClientReady.catch(function (error) { console.error('[Remote client upgrade]', error); });
