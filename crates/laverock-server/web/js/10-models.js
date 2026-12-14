// ---------------------------------------------------------------- models

// Cards remember whether the user expanded them so the install poll can
// re-render the list without collapsing everything.
const expandedModels = new Set();

// Cards are grouped by what the model does. The server sends `task`; the
// capability fallback keeps older remote servers and cached bundles
// working.
const MODEL_TASK_ORDER = ['tts', 'music', 'asr', 'process', 'design', 'vc'];

// Tasks that already have a workspace. Installed models get a button that
// opens it; other tasks are still listed and managed here.
const MODEL_TASK_PAGE = { tts: 'synthesize', music: 'music', process: 'captures' };

function modelTask(model) {
  if (model.task) return model.task;
  const caps = model.capabilities || [];
  if (caps.includes('music')) return 'music';
  if (caps.includes('stt')) return 'asr';
  if (caps.includes('enhance')) return 'process';
  return 'tts';
}

// Manual installs have a manifest but no catalog entry; give them the
// same shape so one card renderer serves both.
function engineAsModel(engine) {
  return {
    id: engine.id,
    dir: engine.id,
    name: engine.name,
    description: '',
    size: '',
    languages: engine.languages || [],
    capabilities: engine.capabilities || [],
    license: engine.license || null,
    min_memory_gb: null,
    memory_short: null,
    task: engine.task,
    note: null,
    unsupported: null,
    installed: true,
    loaded: !!engine.loaded,
    resident: !!engine.resident,
    memory_bytes: engine.memory_bytes ?? null,
    problem: null,
    update_available: false,
    recorded: false,
    engine_id: engine.id,
    job: null,
    manual: true,
  };
}

// Remote clients only know the engines the server reports.
function renderInstalledEngines() {
  renderModelGroups(engines.map((e) => ({ model: engineAsModel(e), installed: true })), true);
}

async function loadModels() {
  if (!session.loopback) {
    $('modelPaths').hidden = true;
    $('modelsNotice').hidden = false;
    renderInstalledEngines();
    return;
  }
  $('modelsNotice').hidden = true;
  try {
    modelsData = await api(`/api/models?lang=${lang}`);
  } catch (e) {
    toast((t("ui.failed_to_load_models")) + e.message, true);
    return;
  }
  $('modelPaths').hidden = false;
  $('modelsDirPath').textContent = modelsData.models_dir || '—';
  renderModels();
  schedulePoll();
}

function engineFor(model) {
  return engines.find((e) => e.id === (model.engine_id || model.dir));
}

// The models list carries the live state; the installed-only view used for
// remote clients falls back to the engine registry it already has.
function modelLoaded(model, engine) {
  return model.loaded !== undefined ? !!model.loaded : !!(engine && engine.loaded);
}

function loadedLabel(model, engine) {
  if (!modelLoaded(model, engine)) return t('models.unloaded');
  return model.memory_bytes
    ? t('models.loaded_state', { size: fmtBytes(model.memory_bytes) })
    : t('models.loaded');
}

function renderModels() {
  const known = new Set();
  const entries = [];
  for (const model of modelsData.models) {
    known.add(model.engine_id || model.dir);
    entries.push({ model, installed: model.installed });
  }

  // Engines whose manifest is not in the catalog (manual installs).
  for (const engine of engines) {
    if (known.has(engine.id)) continue;
    if (modelsData.models.some((m) => m.dir === engine.id)) continue;
    entries.push({ model: engineAsModel(engine), installed: true });
  }

  renderModelGroups(entries, false);
}

function renderModelGroups(entries, readonly) {
  const box = $('modelGroups');
  box.innerHTML = '';

  const groups = new Map();
  for (const entry of entries) {
    const key = modelTask(entry.model);
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(entry);
  }

  let shown = 0;
  for (const key of [...MODEL_TASK_ORDER, 'other']) {
    const items = groups.get(key);
    if (!items || items.length === 0) continue;
    // Installed models first; everything else keeps catalog order.
    items.sort((a, b) => Number(b.installed) - Number(a.installed));
    const title = document.createElement('h2');
    title.className = 'section-title';
    title.textContent = t('models.task.' + key);
    box.appendChild(title);
    const grid = document.createElement('div');
    grid.className = 'grid';
    for (const entry of items) {
      grid.appendChild(modelCard(entry.model, entry.installed, readonly));
    }
    box.appendChild(grid);
    shown += items.length;
  }

  const empty = $('installedEmpty');
  empty.textContent = t(readonly ? 'models.installed.empty' : 'models.empty');
  empty.hidden = shown > 0;
}

// Licence terms, with non-commercial weights called out in the warning
// colour. The URL, when present, is the tooltip.
function licenseChip(license) {
  const suffix = license.noncommercial ? ` · ${t('models.noncommercial')}` : '';
  const title = license.url ? ` title="${esc(license.url)}"` : '';
  return `<span class="chip${license.noncommercial ? ' warn' : ''}"${title}>`
    + `${esc(`${t('models.license')}: ${license.name}${suffix}`)}</span>`;
}

function progressBarHtml(job) {  const pct = typeof job.progress === 'number' ? Math.max(0, Math.min(100, job.progress)) : null;
  const fallback = pct === null
    ? (t("ui.preparing"))
    : (t("ui.downloading"));
  const label = esc(job.stage || fallback);
  const right = pct === null ? '' : `<b>${pct.toFixed(1)}%</b>`;
  const fill = pct === null
    ? '<div class="pbar-fill indeterminate"></div>'
    : `<div class="pbar-fill" style="width:${pct.toFixed(1)}%"></div>`;
  return `<div class="pbar">${fill}</div><div class="pbar-label"><span>${label}</span>${right}</div>`;
}

function modelCard(model, installed, readonly) {
  const job = model.job;
  const running = !!job && job.status === 'running';
  const stale = installed && !!model.problem;
  const failed = !!job && job.status === 'failed' && !installed;
  const cancelled = !!job && job.status === 'cancelled' && !installed;
  const engine = engineFor(model);
  const open = expandedModels.has(model.id);
  const caps = (model.capabilities || []).map(capabilityLabel).join(t("ui.text"));
  const summary = [model.size, caps].filter(Boolean).join(t("ui.text"));
  const toggleTitle = open ? t('models.hide_details') : t('models.show_details');
  const el = document.createElement('div');
  el.className = 'model-card';
  el.innerHTML = `
    <button class="model-toggle" type="button" aria-expanded="${open}" title="${esc(toggleTitle)}">
      <span class="model-head">
        <b>${esc(model.name)}</b>
        ${installed
          ? `<span class="pill ${stale || model.update_available ? 'warn' : 'ok'}">${stale
            ? (t("ui.needs_update"))
            : model.update_available
              ? t('models.update_available')
              : t('models.installed')}</span>`
          : ''}
        <span class="chev" aria-hidden="true"></span>
      </span>
      ${summary ? `<span class="model-summary">${esc(summary)}</span>` : ''}
    </button>
    <div class="model-details"${open ? '' : ' hidden'}>
      ${model.description ? `<div class="model-desc">${esc(model.description)}</div>` : ''}
      ${(model.languages || []).length
        ? `<div class="chips">${(model.languages || []).map((l) => `<span class="chip">${esc(l)}</span>`).join('')}</div>`
        : ''}
      ${model.license ? `<div class="chips">${licenseChip(model.license)}</div>` : ''}
      ${model.note ? `<div class="hint">${esc(model.note)}</div>` : ''}
      ${model.min_memory_gb ? `<div class="hint">${esc(t('models.memory_required', { gb: Math.round(model.min_memory_gb) }))}</div>` : ''}
      ${model.memory_short ? `<div class="hint err">${esc(model.memory_short)}</div>` : ''}
      ${model.unsupported ? `<div class="hint err">${esc(model.unsupported)}</div>` : ''}
      ${stale ? `<div class="hint err">${esc(model.problem)}</div>` : ''}
      ${model.manual ? `<div class="hint">${t("ui.manually_installed_manifest")}</div>` : ''}
      ${installed && !stale ? `<div class="hint">${engine ? esc(engine.kind) + ' · ' : ''}${esc(loadedLabel(model, engine))}</div>` : ''}
      ${installed ? `<div class="hint">${t("ui.directory")}: models/${esc(model.dir)}</div>` : ''}
      ${job && (running || failed || cancelled) ? `<pre class="log">${esc(job.log || '')}</pre>` : ''}
    </div>
    ${running ? progressBarHtml(job) : ''}
    <div class="model-actions"></div>`;

  const toggle = el.querySelector('.model-toggle');
  const details = el.querySelector('.model-details');
  toggle.onclick = () => {
    const next = toggle.getAttribute('aria-expanded') !== 'true';
    toggle.setAttribute('aria-expanded', String(next));
    toggle.title = next ? t('models.hide_details') : t('models.show_details');
    details.hidden = !next;
    if (next) expandedModels.add(model.id);
    else expandedModels.delete(model.id);
  };

  if (readonly) {
    el.querySelector('.model-actions').remove();
    return el;
  }

  const actions = el.querySelector('.model-actions');
  if (installed && !stale && !running) {
    if (MODEL_TASK_PAGE[modelTask(model)]) actions.appendChild(useButton(model));
    if (modelLoaded(model, engine)) actions.appendChild(unloadButton(model));
    actions.appendChild(verifyButton(model));
    // A changed installer means the copy may miss fixes; the same button
    // also repairs files a verify found missing.
    actions.appendChild(reinstallButton(model));
    actions.appendChild(deleteButton(model));
    return el;
  }

  // A directory without a catalog row (manual install, or a model from a
  // retired runner) has nothing to reinstall: its catalog entry is gone.
  // Offer Delete; the problem text points at the replacement.
  if (model.manual) {
    actions.appendChild(deleteButton(model));
    return el;
  }

  const scriptsReady = !!(modelsData && modelsData.scripts_dir);
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'small';
  btn.textContent = running
    ? (t("ui.installing"))
    : stale
      ? (t("ui.reinstall"))
      : failed
        ? (t("ui.retry_install"))
        : (t("ui.download_install"));
  btn.disabled = running || !scriptsReady || !!model.unsupported || !!model.memory_short;
  btn.onclick = () => installModel(model.id);
  actions.appendChild(btn);
  if (running) actions.appendChild(cancelInstallButton(model));
  if (installed) actions.appendChild(deleteButton(model));
  if (!scriptsReady) {
    const hint = document.createElement('span');
    hint.className = 'hint err';
    hint.textContent = t("ui.scripts_directory_not_found");
    actions.appendChild(hint);
  }
  return el;
}

// Open the workspace that uses this model, selecting it there when the
// page has an engine picker.
function useButton(model) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'small';
  btn.textContent = t('models.use');
  btn.onclick = () => {
    const page = MODEL_TASK_PAGE[modelTask(model)];
    if (!page) return;
    if (page === 'synthesize' || page === 'music') {
      const sel = $(page === 'music' ? 'musicEngine' : 'engine');
      const id = model.engine_id || model.dir;
      if ([...sel.options].some((o) => o.value === id)) {
        sel.value = id;
        sel.dispatchEvent(new Event('change'));
      }
    }
    location.hash = '#/' + page;
  };
  return btn;
}

// Free the model's memory while keeping it installed on disk. The card
// refreshes through the model list, which carries the live loaded state.
function unloadButton(model) {
  const id = model.engine_id || model.dir;
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'ghost small';
  btn.textContent = t('models.unload');
  btn.onclick = async () => {
    btn.disabled = true;
    try {
      await api(`/api/engines/${encodeURIComponent(id)}/unload`, { method: 'POST' });
      await Promise.all([loadEngines(), loadModels()]);
      loadSystem();
      toast(t('models.unload_done'));
    } catch (e) {
      btn.disabled = false;
      toast(e.message, true);
    }
  };
  return btn;
}

// Compare the installed files with the baseline recorded at install time
// and report missing or size-changed files by name.
function verifyButton(model) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'ghost small';
  btn.textContent = t('models.verify');
  btn.onclick = async () => {
    btn.disabled = true;
    try {
      const report = await api(`/api/models/${encodeURIComponent(model.id)}/verify`, { method: 'POST' });
      if (!report.recorded) {
        toast(t('models.verify_no_record'), true);
        return;
      }
      if (report.ok) {
        toast(t('models.verify_ok', { count: report.checked }));
        return;
      }
      const files = [...(report.missing || []), ...(report.changed || [])];
      const shown = files.slice(0, 4).join(', ') + (files.length > 4 ? ', …' : '');
      toast(t('models.verify_failed', { count: files.length, files: shown }), true);
    } catch (e) {
      toast(t('models.verify_error') + e.message, true);
    } finally {
      btn.disabled = false;
    }
  };
  return btn;
}

// Re-run the installer over the installed copy: a model update when the
// installer changed, a repair when verify found damage.
function reinstallButton(model) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = model.update_available ? 'small' : 'ghost small';
  const label = () => (model.update_available ? t('models.update') : t('models.reinstall'));
  btn.textContent = label();
  btn.onclick = async () => {
    const ok = await confirmAction(
      t('models.reinstall_confirm', { model: model.name }),
      { title: label(), okText: label() },
    );
    if (!ok) return;
    await installModel(model.id, true);
  };
  return btn;
}

// Deleting removes files from disk, so it goes through the same
// confirmation dialog as the other destructive actions.
function deleteButton(model) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'ghost danger small';
  btn.textContent = t('ui.delete_model');
  btn.onclick = async () => {
    const ok = await confirmAction(
      t('ui.confirm_delete_message', { model: model.name }),
      { title: t('ui.delete_model'), okText: t('ui.delete_model') },
    );
    if (!ok) return;
    btn.disabled = true;
    try {
      await api(`/api/models/${encodeURIComponent(model.id)}`, { method: 'DELETE' });
      toast(t('ui.model_deleted', { model: model.name }));
      await Promise.all([loadEngines(), loadModels()]);
    } catch (e) {
      btn.disabled = false;
      toast(t('ui.could_not_delete_model') + e.message, true);
    }
  };
  return btn;
}

// Stop a running install. The server kills the download script and its
// children; the card turns into a "cancelled" state once the thread has
// noticed, and the partial download stays for a later retry.
function cancelInstallButton(model) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'ghost small';
  btn.textContent = t('ui.cancel_install');
  btn.onclick = async () => {
    btn.disabled = true;
    try {
      await api(`/api/models/${encodeURIComponent(model.id)}/cancel`, { method: 'POST' });
      toast(t('ui.cancel_requested'));
      await loadModels();
    } catch (e) {
      btn.disabled = false;
      toast(t('ui.could_not_cancel_the_install') + e.message, true);
    }
  };
  return btn;
}

async function installModel(id, force = false) {
  try {
    await api(`/api/models/${encodeURIComponent(id)}/install`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ force }),
    });
  } catch (e) {
    toast((t("ui.could_not_start_the_install")) + e.message, true);
    return;
  }
  toast(t("ui.download_started_progress_is_shown"));
  await loadModels();
  // A small or cached install can finish before the first poll, and the
  // poll is what normally refreshes the engine registry. Check once here
  // so the new engine appears in Synthesize either way.
  const model = modelsData && modelsData.models.find((m) => m.id === id);
  if (!model || !model.job || model.job.status !== 'running') {
    await loadEngines();
    loadHealth();
  }
}

function schedulePoll() {
  if (modelsTimer) {
    clearInterval(modelsTimer);
    modelsTimer = null;
  }
  if (!modelsData || !modelsData.models.some((m) => m.job && m.job.status === 'running')) return;
  modelsTimer = setInterval(async () => {
    // The install runs on the server, so keep watching even after the
    // user leaves Models: the engine list must be current the next time
    // they open Synthesize.
    if (!session.loopback) {
      clearInterval(modelsTimer);
      modelsTimer = null;
      return;
    }
    try {
      modelsData = await api(`/api/models?lang=${lang}`);
    } catch (_) {
      return;
    }
    if (currentPage() === 'models') renderModels();
    const running = modelsData.models.some((m) => m.job && m.job.status === 'running');
    if (!running) {
      clearInterval(modelsTimer);
      modelsTimer = null;
      const failed = modelsData.models.some((m) => m.job && m.job.status === 'failed' && !m.installed);
      const cancelled = modelsData.models.some((m) => m.job && m.job.status === 'cancelled' && !m.installed);
      await loadEngines();
      await loadModels();
      // An STT model install flips the transcribe health flag.
      loadHealth();
      toast(cancelled && !failed
        ? t("ui.install_cancelled")
        : failed
          ? (t("ui.install_failed_see_the_log"))
          : (t("ui.install_finished")), failed);
    }
  }, 1500);
}
