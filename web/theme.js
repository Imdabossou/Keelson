// Runs before the first paint, so the page never flashes the wrong look.
// Light or dark belongs to the person; which theme belongs to their company, remembered here from last time.
(function () {
  var root = document.documentElement;
  var media = window.matchMedia('(prefers-color-scheme: dark)');
  var held = null;
  var set = [];
  function read(key) {
    try { return localStorage.getItem(key); } catch (e) { return null; }
  }
  function apply() {
    var pref = read('ks-theme');
    var mode = pref === 'light' || pref === 'dark' ? pref : media.matches ? 'dark' : 'light';
    var skin = held;
    if (!skin) { try { skin = JSON.parse(read('ks-skin')); } catch (e) { skin = null; } }
    root.dataset.theme = mode;
    root.dataset.skin = skin && skin.base === 'basic' ? 'basic' : 'harbour';
    // Moving or still: the person's own choice first, then their company's theme. Basic is still.
    var own = read('ks-motion');
    root.dataset.motion = own === 'on' || own === 'off' ? own : skin && (skin.motion === false || (skin.motion === undefined && skin.base === 'basic')) ? 'off' : 'on';
    set.forEach(function (name) { root.style.removeProperty(name); });
    set = [];
    var vars = skin && skin[mode];
    if (vars) {
      Object.keys(vars).forEach(function (name) {
        if (name.indexOf('--') === 0) { root.style.setProperty(name, vars[name]); set.push(name); }
      });
    }
  }
  media.addEventListener('change', apply);
  apply();
  window.ksApplyLook = apply;
  // Used by the app when it knows the company's theme, and works even where storage is blocked.
  window.ksHoldSkin = function (skin) {
    held = skin;
    try { localStorage.setItem('ks-skin', JSON.stringify(skin)); } catch (e) { /* private mode */ }
    apply();
  };
})();
