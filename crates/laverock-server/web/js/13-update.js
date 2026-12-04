// ---------------------------------------------------------------- updates
//
// The desktop shell installs updates through the Tauri updater plugin. A
// browser (or a paired phone) cannot, so it asks the server, which reads
// the same GitHub manifest and reports whether a newer build exists.
// Both paths share the settings card and the top banner.

const UPDATE_CHECKED_KEY = 'laverock.updateCheckedAt';
const UPDATE_DISMISSED_KEY = 'laverock.updateDismissed';
const UPDATE_CHECK_INTERVAL = 24 * 60 * 60 * 1000;
const RELEASES_URL = 'https://github.com/chen3feng/laverock/releases';

let updateInfo = null;

function updateChannelValue() {
  return ($('updateChannel') && $('updateChannel').value) || 'prerelease';
}

// The desktop command needs the channel, and it cannot read the server's
// settings store itself. Load them once on loopback (the desktop origin).
async function updateChannelForCheck() {
  if (serverSettings && serverSettings.update_channel) return serverSettings.update_channel;
  if (session.loopback) {
    try {
      serverSettings = await api('/api/settings');
      return serverSettings.update_channel || 'prerelease';
    } catch (_) { /* fall back to the default channel */ }
  }
  return 'prerelease';
}

function updateLatest(info) {
  return info ? (info.version || info.latest || null) : null;
}

function updateAvailable(info) {
  if (!info) return false;
  // The desktop command returns an update object or null; the server
  // endpoint returns an explicit `available` flag.
  return typeof info.available === 'boolean' ? info.available : true;
}

function hideUpdateBanner() {
  $('updateBanner').hidden = true;
}

function showUpdateBanner(latest, desktop) {
  if (localStorage.getItem(UPDATE_DISMISSED_KEY) === latest) return;
  $('updateBannerText').textContent = t('update.banner', { version: latest });
  $('updateBannerAction').textContent = desktop ? t('update.install') : t('update.download');
  $('updateBanner').hidden = false;
}

function renderUpdate(info, { silent = false, error = null } = {}) {
  const status = $('updateStatus');
  const latest = updateLatest(info);
  const available = updateAvailable(info);
  const desktop = isDesktopApp();

  $('installUpdate').hidden = !(desktop && available);
  $('downloadUpdate').hidden = !(available && !desktop);
  $('downloadUpdate').href = (info && info.url) || RELEASES_URL;

  if (error) {
    if (!silent) {
      status.className = 'hint err';
      status.textContent = t('update.failed') + error;
    }
    hideUpdateBanner();
    return;
  }

  if (available && latest) {
    status.className = 'hint ok';
    status.textContent = t('update.available', { version: latest });
    showUpdateBanner(latest, desktop);
  } else {
    status.className = 'hint';
    status.textContent = info && info.reason === 'no_stable_release'
      ? t('update.no_stable')
      : t('update.up_to_date');
    if (silent) status.textContent = '';
    hideUpdateBanner();
  }
}

async function checkForUpdates({ silent = false } = {}) {
  const button = $('checkUpdate');
  if (!silent) {
    button.disabled = true;
    $('updateStatus').className = 'hint';
    $('updateStatus').textContent = t('update.checking');
    $('updateProgressWrap').hidden = true;
  }
  try {
    let info;
    if (isDesktopApp()) {
      const channel = await updateChannelForCheck();
      info = await tauriInvoke('check_update', { allowPrerelease: channel !== 'stable' });
    } else {
      info = await api('/api/update');
    }
    updateInfo = info;
    localStorage.setItem(UPDATE_CHECKED_KEY, String(Date.now()));
    renderUpdate(info, { silent });
  } catch (e) {
    updateInfo = null;
    renderUpdate(null, { silent, error: e.message });
  } finally {
    if (!silent) button.disabled = false;
  }
}

async function installUpdate() {
  if (!isDesktopApp()) return;
  const button = $('installUpdate');
  button.disabled = true;
  $('checkUpdate').disabled = true;
  $('updateProgressWrap').hidden = false;
  $('updateProgressBar').classList.add('indeterminate');
  $('updateProgressBar').style.width = '';
  $('updateProgressText').textContent = t('update.downloading_unknown');
  $('updateProgressPct').textContent = '';
  $('updateStatus').className = 'hint';
  $('updateStatus').textContent = '';

  let timer = null;
  try {
    timer = setInterval(async () => {
      try {
        const p = await tauriInvoke('update_progress');
        const pct = p.percent == null ? null : Math.round(p.percent);
        if (pct == null) {
          $('updateProgressBar').classList.add('indeterminate');
          $('updateProgressBar').style.width = '';
          $('updateProgressText').textContent = t('update.downloading_unknown');
          $('updateProgressPct').textContent = '';
        } else {
          $('updateProgressBar').classList.remove('indeterminate');
          $('updateProgressBar').style.width = pct + '%';
          $('updateProgressText').textContent = t('update.downloading', { percent: pct });
          $('updateProgressPct').textContent = pct + '%';
        }
      } catch (_) { /* the app may be restarting */ }
    }, 400);
    await tauriInvoke('install_update');
    // The app normally restarts (macOS) or exits (Windows) here. If the
    // command returns, the new bundle is in place but the page is stale.
    $('updateProgressText').textContent = t('update.installed');
    $('updateStatus').className = 'hint ok';
    $('updateStatus').textContent = t('update.restart');
  } catch (e) {
    $('updateProgressWrap').hidden = true;
    $('updateStatus').className = 'hint err';
    $('updateStatus').textContent = t('update.failed') + e.message;
    $('downloadUpdate').hidden = false;
  } finally {
    if (timer) clearInterval(timer);
    button.disabled = false;
    $('checkUpdate').disabled = false;
  }
}

// Auto-check once a day, after the first paint. Manual checks always run.
function scheduleUpdateCheck() {
  const last = Number(localStorage.getItem(UPDATE_CHECKED_KEY) || 0);
  if (Date.now() - last < UPDATE_CHECK_INTERVAL) return;
  setTimeout(() => checkForUpdates({ silent: true }), 3000);
}

$('checkUpdate').onclick = () => checkForUpdates();
$('installUpdate').onclick = installUpdate;
$('downloadUpdate').href = RELEASES_URL;

$('updateBannerAction').onclick = () => {
  if (isDesktopApp() && updateInfo) {
    installUpdate();
  } else {
    window.open((updateInfo && updateInfo.url) || RELEASES_URL, '_blank', 'noopener');
  }
};
$('updateBannerDismiss').onclick = () => {
  const latest = updateLatest(updateInfo);
  if (latest) localStorage.setItem(UPDATE_DISMISSED_KEY, latest);
  hideUpdateBanner();
};

$('updateChannel').onchange = async () => {
  if (!serverSettings) return;
  const status = $('updateStatus');
  try {
    serverSettings = await api('/api/settings', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ...serverSettings, update_channel: updateChannelValue() }),
    });
    status.className = 'hint ok';
    status.textContent = t('update.channel_saved');
    toast(t('update.channel_saved'));
    // The other channel may answer differently.
    checkForUpdates();
  } catch (e) {
    status.className = 'hint err';
    status.textContent = t('update.failed') + e.message;
  }
};
