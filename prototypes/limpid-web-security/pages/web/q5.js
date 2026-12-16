// Question 5: write a marker to every kind of storage, after reporting what
// was already there. Shared by the local page and the website page.
(async () => {
  const role = new URLSearchParams(location.search).get('role') || 'local';
  const R = { origin: location.origin, role };
  R.localStorage_before = localStorage.getItem('marker');
  R.sessionStorage_before = sessionStorage.getItem('marker');
  R.cookie_before = document.cookie || null;
  const db = await new Promise((res) => { const r = indexedDB.open('q5', 1); r.onupgradeneeded = () => r.result.createObjectStore('s'); r.onsuccess = () => res(r.result); r.onerror = () => res(null); });
  R.indexedDB_before = db ? await new Promise((res) => { const g = db.transaction('s').objectStore('s').get('marker'); g.onsuccess = () => res(g.result || null); g.onerror = () => res('error'); }) : 'no indexedDB';
  try { R.cache_before = (await caches.keys()).join(',') || null; } catch (e) { R.cache_before = 'no caches: ' + e.message; }
  if (role !== 'reader') {
    localStorage.setItem('marker', role);
    sessionStorage.setItem('marker', role);
    document.cookie = 'marker=' + role + '; max-age=3600';
    if (db) await new Promise((res) => { const t = db.transaction('s', 'readwrite'); t.objectStore('s').put(role, 'marker'); t.oncomplete = res; t.onerror = res; });
    try { await (await caches.open('q5-' + role)).put('/q5-cache', new Response('x')); } catch (e) {}
    R.cookie_after = document.cookie || null;
  }
  document.getElementById('results').textContent = JSON.stringify(R);
  document.documentElement.dataset.done = '1';
})();
