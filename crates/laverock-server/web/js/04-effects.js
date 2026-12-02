// ---------------------------------------------------------------- effects
//
// Post-processing chain editor. The catalog (effect kinds, parameter
// ranges, labels) comes from the server so the UI and the validator share
// one source of truth. Chains are plain JSON arrays, which is exactly what
// the synthesis endpoint and the preset API accept.

let effectCatalog = [];
let effectPresets = [];
// Chain applied to the next synthesis request. Empty means "send nothing";
// the server then falls back to the selected voice's default preset.
let synthChain = [];
let synthPresetId = '';

// State of the open editor.
let editorChain = [];
let editorPresetId = '';
let editorHistoryId = null;
let editorHistoryTask = null;

const MAX_EFFECTS = 16;

function effectDef(kind) {
  return effectCatalog.find((d) => d.kind === kind) || null;
}

function effectLabel(kind) {
  const def = effectDef(kind);
  return def ? t(def.label_key) : kind;
}

function defaultEffect(kind) {
  const def = effectDef(kind);
  const effect = { type: kind };
  if (def) for (const p of def.params) effect[p.name] = p.default;
  return effect;
}

function cloneChain(chain) {
  return (chain && chain.effects ? chain.effects : []).map((e) => ({ ...e }));
}

function presetById(id) {
  return effectPresets.find((p) => p.id === id) || null;
}

function effectPresetLabel(id) {
  const preset = presetById(id);
  return preset ? preset.name : '';
}

function chainSummary(chain) {
  if (!chain || !chain.length) return t('effects.none');
  const labels = chain.slice(0, 3).map((e) => effectLabel(e.type));
  const rest = chain.length - labels.length;
  return labels.join(' · ') + (rest > 0 ? ` · +${rest}` : '');
}

async function loadEffects() {
  try {
    const d = await api('/api/effects');
    effectCatalog = d.catalog || [];
    effectPresets = d.presets || [];
  } catch (_) {
    return;
  }
  fillEffectSelects();
  renderSynthEffectSummary();
  if (typeof renderVoices === 'function' && profiles.length) renderVoices();
}

function effectOption(value, label) {
  const o = document.createElement('option');
  o.value = value;
  o.textContent = label;
  return o;
}

function fillPresetSelect(sel, current) {
  if (!sel) return;
  sel.innerHTML = '';
  sel.appendChild(effectOption('', t('effects.preset.none')));
  for (const p of effectPresets) sel.appendChild(effectOption(p.id, p.name));
  sel.value = effectPresets.some((p) => p.id === current) ? current : '';
}

function fillEffectSelects() {
  fillPresetSelect($('effectPreset'), synthPresetId);
  fillPresetSelect($('effectPresetSelect'), editorPresetId);
  const add = $('effectAddSelect');
  if (add) {
    const current = add.value;
    add.innerHTML = '';
    for (const def of effectCatalog) add.appendChild(effectOption(def.kind, t(def.label_key)));
    if (effectCatalog.some((d) => d.kind === current)) add.value = current;
  }
  $('effectPresetDelete').disabled = !editorPresetId;
}

// The chain the next synthesis will actually use: the explicit chain, or
// the selected voice's default preset.
function voiceDefaultPreset() {
  const p = typeof selectedProfile === 'function' ? selectedProfile() : null;
  return p && p.effect_preset ? presetById(p.effect_preset) : null;
}

function synthChainActive() {
  return synthChain.length > 0 || !!voiceDefaultPreset();
}

function renderSynthEffectSummary() {
  const el = $('effectSummary');
  if (!el) return;
  if (synthChain.length) {
    const preset = synthPresetId ? presetById(synthPresetId) : null;
    el.textContent = preset ? preset.name : chainSummary(synthChain);
  } else {
    const preset = voiceDefaultPreset();
    el.textContent = preset
      ? `${t('effects.voiceDefault')}: ${preset.name}`
      : t('effects.none');
  }
  // Effects run on the finished clip, so the sentence-streaming player
  // cannot be used while a chain is active.
  const stream = $('streamAudio');
  if (stream) {
    stream.disabled = synthChainActive();
    if (stream.disabled) stream.checked = false;
  }
}

$('effectPreset').onchange = () => {
  synthPresetId = $('effectPreset').value;
  const preset = presetById(synthPresetId);
  synthChain = preset ? cloneChain(preset.chain) : [];
  renderSynthEffectSummary();
  if (typeof saveDraft === 'function') saveDraft();
};

$('effectEdit').onclick = () => openEffectEditor();

// ---------------------------------------------------------------- editor

function openEffectEditor({ history = null } = {}) {
  if (history) {
    editorHistoryId = history.id;
    editorHistoryTask = taskOf(history);
    editorChain = cloneChain(history.effects);
    editorPresetId = '';
    $('effectPresetName').value = history.effect_preset || '';
    $('effectTitle').textContent = t('effects.history.edit');
    $('effectApply').textContent = t('effects.apply');
  } else {
    editorHistoryId = null;
    editorHistoryTask = null;
    editorChain = synthChain.map((e) => ({ ...e }));
    editorPresetId = synthPresetId;
    $('effectPresetName').value = presetById(editorPresetId)?.name || '';
    $('effectTitle').textContent = t('effects.edit');
    $('effectApply').textContent = t('effects.apply');
  }
  $('effectHint').textContent = t('effects.chainHint');
  $('effectSaveHint').textContent = t('effects.presetHint');
  $('effectPresetName').placeholder = t('effects.name.ph');
  $('effectAddBtn').textContent = t('effects.add');
  $('effectPresetSave').textContent = t('effects.saveAs');
  $('effectPresetDelete').textContent = t('effects.deletePreset');
  $('effectReset').textContent = t('effects.reset');
  $('effectClose').textContent = t('effects.close');
  fillEffectSelects();
  $('effectPresetSelect').value = editorPresetId;
  renderEffectRows();
  $('effectOverlay').classList.add('show');
}

function closeEffectEditor() {
  $('effectOverlay').classList.remove('show');
  editorHistoryId = null;
  editorHistoryTask = null;
}

function renderEffectRows() {
  const host = $('effectRows');
  host.innerHTML = '';
  if (!editorChain.length) {
    const p = document.createElement('p');
    p.className = 'hint';
    p.textContent = t('effects.empty');
    host.appendChild(p);
    return;
  }
  editorChain.forEach((effect, index) => {
    const def = effectDef(effect.type);
    if (!def) return;
    const row = document.createElement('div');
    row.className = 'effect-row';

    const head = document.createElement('div');
    head.className = 'effect-head';
    const title = document.createElement('b');
    title.textContent = effectLabel(effect.type);
    head.appendChild(title);
    const tools = document.createElement('span');
    tools.className = 'effect-tools';
    tools.appendChild(effectTool('↑', t('effects.moveUp'), index === 0, () => {
      [editorChain[index - 1], editorChain[index]] = [editorChain[index], editorChain[index - 1]];
      renderEffectRows();
    }));
    tools.appendChild(effectTool('↓', t('effects.moveDown'), index === editorChain.length - 1, () => {
      [editorChain[index + 1], editorChain[index]] = [editorChain[index], editorChain[index + 1]];
      renderEffectRows();
    }));
    tools.appendChild(effectTool('×', t('effects.remove'), false, () => {
      editorChain.splice(index, 1);
      renderEffectRows();
    }));
    head.appendChild(tools);
    row.appendChild(head);

    const grid = document.createElement('div');
    grid.className = 'effect-params';
    for (const spec of def.params) grid.appendChild(effectParamControl(effect, spec));
    row.appendChild(grid);
    host.appendChild(row);
  });
}

function effectTool(text, title, disabled, onClick) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'ghost small effect-tool';
  btn.textContent = text;
  btn.title = title;
  btn.disabled = disabled;
  btn.onclick = onClick;
  return btn;
}

function effectParamControl(effect, spec) {
  const box = document.createElement('div');
  const label = document.createElement('label');
  label.textContent = t(spec.label_key);
  const row = document.createElement('div');
  row.className = 'prompt-box';
  const input = document.createElement('input');
  input.type = 'range';
  input.min = String(spec.min);
  input.max = String(spec.max);
  input.step = String(spec.step);
  input.value = String(effect[spec.name] ?? spec.default);
  const out = document.createElement('span');
  out.className = 'fileinfo';
  out.style.minWidth = '4.2em';
  const readout = () => `${input.value}${spec.unit ? ' ' + spec.unit : ''}`;
  out.textContent = readout();
  input.oninput = () => {
    effect[spec.name] = Number(input.value);
    out.textContent = readout();
  };
  row.append(input, out);
  box.append(label, row);
  return box;
}

$('effectAddBtn').onclick = () => {
  const kind = $('effectAddSelect').value;
  if (!kind) return;
  if (editorChain.length >= MAX_EFFECTS) {
    toast(t('effects.max', { n: MAX_EFFECTS }), true);
    return;
  }
  editorChain.push(defaultEffect(kind));
  renderEffectRows();
};

$('effectReset').onclick = () => {
  editorChain = [];
  editorPresetId = '';
  $('effectPresetSelect').value = '';
  $('effectPresetDelete').disabled = true;
  renderEffectRows();
};

$('effectPresetSelect').onchange = () => {
  editorPresetId = $('effectPresetSelect').value;
  const preset = presetById(editorPresetId);
  if (preset) {
    editorChain = cloneChain(preset.chain);
    $('effectPresetName').value = preset.name;
  }
  $('effectPresetDelete').disabled = !editorPresetId;
  renderEffectRows();
};

async function saveEffectPreset(update) {
  const name = $('effectPresetName').value.trim();
  if (!name) {
    toast(t('effects.needName'), true);
    return;
  }
  const body = JSON.stringify({ name, chain: { effects: editorChain } });
  try {
    let preset;
    if (update && editorPresetId) {
      preset = await api(`/api/effects/presets/${encodeURIComponent(editorPresetId)}`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body,
      });
      toast(t('effects.updated', { name: preset.name }));
    } else {
      preset = await api('/api/effects/presets', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body,
      });
      toast(t('effects.saved', { name: preset.name }));
    }
    editorPresetId = preset.id;
    await loadEffects();
    $('effectPresetSelect').value = editorPresetId;
    $('effectPresetName').value = preset.name;
    $('effectPresetDelete').disabled = false;
    $('effectPresetSave').textContent = t('effects.saveAs');
  } catch (e) {
    toast(t('effects.saveFailed') + e.message, true);
  }
}

$('effectPresetSave').onclick = () => saveEffectPreset(!!editorPresetId);
$('effectPresetName').addEventListener('input', () => {
  // Editing the name of a loaded preset turns the action into an update.
  $('effectPresetSave').textContent = editorPresetId ? t('effects.update') : t('effects.saveAs');
});

$('effectPresetDelete').onclick = async () => {
  const preset = presetById(editorPresetId);
  if (!preset) return;
  const yes = await confirmAction(
    t('effects.deleteConfirm', { name: preset.name }),
    { title: t('effects.deletePreset'), okText: t('ui.delete') },
  );
  if (!yes) return;
  try {
    await api(`/api/effects/presets/${encodeURIComponent(preset.id)}`, { method: 'DELETE' });
    editorPresetId = '';
    await loadEffects();
    $('effectPresetSelect').value = '';
    $('effectPresetDelete').disabled = true;
    toast(t('effects.deleted', { name: preset.name }));
  } catch (e) {
    toast(t('effects.saveFailed') + e.message, true);
  }
};

$('effectClose').onclick = closeEffectEditor;
$('effectOverlay').onclick = (e) => {
  if (e.target === $('effectOverlay')) closeEffectEditor();
};

$('effectApply').onclick = async () => {
  if (editorHistoryId) {
    await applyEffectsToHistory();
    return;
  }
  synthChain = editorChain.map((e) => ({ ...e }));
  // Keep the preset link only while the chain still matches it.
  const preset = editorPresetId ? presetById(editorPresetId) : null;
  synthPresetId = preset && JSON.stringify(preset.chain.effects) === JSON.stringify(synthChain)
    ? preset.id
    : '';
  closeEffectEditor();
  renderSynthEffectSummary();
  if (typeof saveDraft === 'function') saveDraft();
};

async function applyEffectsToHistory() {
  const id = editorHistoryId;
  const task = editorHistoryTask;
  const chain = editorChain.map((e) => ({ ...e }));
  const preset = presetById(editorPresetId) || null;
  const body = JSON.stringify({ chain: { effects: chain }, preset: preset ? preset.name : null });
  const btn = $('effectApply');
  btn.disabled = true;
  try {
    await api(`/api/history/${encodeURIComponent(id)}/effects`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body,
    });
    toast(t('effects.applied'));
    closeEffectEditor();
    refreshHistoryViews(task);
  } catch (e) {
    toast(t('effects.applyFailed') + e.message, true);
  } finally {
    btn.disabled = false;
  }
}

function refreshHistoryViews(task) {
  if (currentPage() === 'history') loadHistory();
  if (task === 'tts') loadRecentResults('tts', 'synthRecent', 'synthRecentTitle');
  else if (task === 'music') loadRecentResults('music', 'musicRecent', 'musicRecentTitle');
  else if (task === 'vc') loadRecentResults('vc', 'convertRecent', 'convertRecentTitle');
}
