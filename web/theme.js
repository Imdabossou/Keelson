// Runs before the first paint, so the page never flashes the wrong theme.
(function () {
  var t = null;
  try { t = localStorage.getItem('ks-theme'); } catch (e) { /* private mode */ }
  if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t;
})();
