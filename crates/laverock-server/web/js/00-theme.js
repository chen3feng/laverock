// ---------------------------------------------------------------- theme
//
// Light / Dark / Auto. Auto resolves `prefers-color-scheme` and keeps up with
// the system appearance, so when macOS or iOS is set to Auto the page follows
// it at sunset/sunrise. The choice is stored on this device, like the
// interface language. index.html applies it before first paint; this file
// handles the Settings control and live system changes.

const THEME_KEY = 'laverock.theme';
const themeQuery = window.matchMedia
  ? window.matchMedia('(prefers-color-scheme: dark)')
  : null;

function savedThemePref() {
  const saved = localStorage.getItem(THEME_KEY);
  return saved === 'light' || saved === 'dark' ? saved : 'auto';
}

function resolveTheme(pref) {
  if (pref === 'light' || pref === 'dark') return pref;
  return themeQuery && themeQuery.matches ? 'dark' : 'light';
}

// `color-scheme` tells WebKit to draw native controls (selects, scrollbars,
// pickers) in the same scheme; theme-color tints Safari's toolbar.
function paintTheme(pref) {
  const theme = resolveTheme(pref);
  const root = document.documentElement;
  root.dataset.theme = theme;
  root.style.colorScheme = theme;
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.setAttribute('content', theme === 'dark' ? '#0e0f13' : '#f5f7fb');
}

let themePref = savedThemePref();
paintTheme(themePref);

function syncThemeSelect() {
  const sel = $('settingsTheme');
  if (sel) sel.value = themePref;
}

function setTheme(pref, { persist = true } = {}) {
  themePref = pref === 'light' || pref === 'dark' ? pref : 'auto';
  if (persist) {
    if (themePref === 'auto') localStorage.removeItem(THEME_KEY);
    else localStorage.setItem(THEME_KEY, themePref);
  }
  paintTheme(themePref);
  syncThemeSelect();
}

if (themeQuery) {
  const onSystemChange = () => {
    if (themePref === 'auto') paintTheme(themePref);
  };
  // addListener is the older Safari spelling; current WebKit has addEventListener.
  if (themeQuery.addEventListener) themeQuery.addEventListener('change', onSystemChange);
  else if (themeQuery.addListener) themeQuery.addListener(onSystemChange);
}

$('settingsTheme').onchange = () => setTheme($('settingsTheme').value);
syncThemeSelect();
