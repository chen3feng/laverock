// ---------------------------------------------------------------- audiobooks

// A book is an ordered list of chapters; each chapter is an ordered list of
// text segments with its own voice, trim and gain. The editor keeps a local
// draft so reordering, duplicating and deleting never hits the server until
// Save. Generated audio is cached per segment by the server.
let bookList = [];
let currentBook = null;
let bookDraft = null;
let bookSynthJobId = null;

const cloneBook = (book) => JSON.parse(JSON.stringify(book));

function bookNewId(prefix) {
  return prefix + Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
}

async function loadAudiobooks() {
  // A language switch rebuilds the dynamic rows from the draft; keep any
  // in-progress edits first.
  if (bookDraft) collectBookEditor();
  try {
    bookList = await api('/api/audiobooks');
  } catch (e) {
    toast(t('audiobooks.load_failed') + e.message, true);
    return;
  }
  renderBookGrid();
  if (bookDraft) {
    renderBookChapters();
    renderBookExport();
  }
}

function bookTotals(book) {
  const chapters = (book.chapters || []).length;
  const segments = (book.chapters || []).reduce((n, c) => n + (c.segments || []).length, 0);
  const duration = (book.chapters || []).reduce(
    (sum, c) => sum + (c.segments || []).reduce((s, seg) => s + (seg.tts_duration || 0), 0),
    0,
  );
  return { chapters, segments, duration };
}

function renderBookGrid() {
  const grid = $('bookGrid');
  if (!grid) return;
  grid.innerHTML = '';
  $('booksEmpty').hidden = bookList.length > 0;
  for (const book of bookList) {
    const totals = bookTotals(book);
    const el = document.createElement('div');
    el.className = 'voice-card';
    el.dataset.id = book.id;
    el.innerHTML = `
      <div class="voice-top"><b>${esc(book.name)}</b></div>
      <div class="voice-meta">${esc(t('audiobooks.chapters', { n: totals.chapters }))} · ${esc(t('audiobooks.segments', { n: totals.segments }))} · ${fmtDur(totals.duration)} · ${fmtDate(book.updated_at)}</div>
      <div class="voice-actions">
        <button class="ghost small open" type="button">${esc(t('audiobooks.open'))}</button>
        <button class="ghost small danger del" type="button">${esc(t('ui.delete'))}</button>
      </div>`;
    el.querySelector('.open').onclick = () => openBook(book);
    el.querySelector('.del').onclick = () => deleteBook(book);
    grid.appendChild(el);
  }
}

// The preset-voice choice parameter an engine declares. Qwen and Ming call
// it `speaker`, Kokoro calls it `voice`; other choice parameters (language,
// num_beams, …) are not voices.
function presetVoiceParam(engine) {
  const params = (engine && engine.parameters) || [];
  return params.find((p) => p.name === 'speaker' && (p.options || []).length)
    || params.find((p) => p.name === 'voice' && (p.options || []).length)
    || null;
}

// Voices offered for an engine: its preset speakers, plus saved reference
// voices when it can clone. A saved voice is a reference clip, so a preset
// or voice_design engine cannot use one.
function engineVoiceOptions(engine) {
  const out = [];
  const preset = presetVoiceParam(engine);
  if (preset) {
    for (const o of preset.options) {
      out.push({ value: 'speaker:' + o.value, label: paramOptionLabel(o), preset: true });
    }
  }
  if (engineUsesClone(engine)) {
    for (const p of profiles) out.push({ value: p.id, label: p.name, preset: false });
  }
  return out;
}

function fillBookVoiceSelect(sel, engineId, selected, defaultLabel) {
  if (!sel) return [];
  const options = engineVoiceOptions(engines.find((e) => e.id === engineId));
  sel.innerHTML = '';
  const none = document.createElement('option');
  none.value = '';
  none.textContent = t(defaultLabel || 'audiobooks.voice.default');
  sel.appendChild(none);
  const add = (list, parent) => {
    for (const o of list) {
      const el = document.createElement('option');
      el.value = o.value;
      el.textContent = o.label;
      parent.appendChild(el);
    }
  };
  const presets = options.filter((o) => o.preset);
  const saved = options.filter((o) => !o.preset);
  if (presets.length && saved.length) {
    const presetGroup = document.createElement('optgroup');
    presetGroup.label = t('audiobooks.voice.presets');
    add(presets, presetGroup);
    sel.appendChild(presetGroup);
    const savedGroup = document.createElement('optgroup');
    savedGroup.label = t('audiobooks.voice.saved');
    add(saved, savedGroup);
    sel.appendChild(savedGroup);
  } else {
    add(options, sel);
  }
  const values = options.map((o) => o.value);
  sel.value = values.includes(selected) ? selected : '';
  return values;
}

// The engine the editor is actually showing. A freshly imported book has no
// engine on disk yet, while its select already points at the first one.
function bookEngineId() {
  const sel = $('bookEngine');
  return (sel && sel.value) || (bookDraft && bookDraft.engine_id) || '';
}

// Speech engines, saved voices and effect presets. The empty value means
// "engine default" / "no chain".
function fillBookPickers(book, engineSel, voiceSel, presetSel) {
  if (!engineSel) return;
  const speech = engines.filter(
    (e) => (e.task || (e.kind === 'music' ? 'music' : 'tts')) === 'tts');
  engineSel.innerHTML = '';
  if (!speech.length) {
    const o = document.createElement('option');
    o.value = '';
    o.textContent = t('ui.no_models_found_download_one');
    engineSel.appendChild(o);
  }
  for (const e of speech) {
    const o = document.createElement('option');
    o.value = e.id;
    o.textContent = e.name;
    engineSel.appendChild(o);
  }
  if (book.engine_id) {
    if (!speech.some((e) => e.id === book.engine_id)) {
      const o = document.createElement('option');
      o.value = book.engine_id;
      o.textContent = book.engine_id;
      engineSel.appendChild(o);
    }
    engineSel.value = book.engine_id;
  }

  fillBookVoiceSelect(voiceSel, engineSel.value, book.voice_id, 'audiobooks.voice.default');

  if (!presetSel) return;
  presetSel.innerHTML = '';
  const noPreset = document.createElement('option');
  noPreset.value = '';
  noPreset.textContent = t('audiobooks.preset.none');
  presetSel.appendChild(noPreset);
  for (const p of effectPresets) {
    const o = document.createElement('option');
    o.value = p.id;
    o.textContent = p.name;
    presetSel.appendChild(o);
  }
  if (book.effect_preset) {
    if (!effectPresets.some((p) => p.id === book.effect_preset)) {
      const o = document.createElement('option');
      o.value = book.effect_preset;
      o.textContent = book.effect_preset;
      presetSel.appendChild(o);
    }
    presetSel.value = book.effect_preset;
  }
}

// The engine's manifest parameters, minus the preset-voice choice: that one
// is presented in the voice dropdown instead of the control grid.
function bookParamSpecs(engine) {
  const preset = presetVoiceParam(engine);
  return ((engine && engine.parameters) || []).filter((p) => !preset || p.name !== preset.name);
}

// Render the same control grid the synthesize page uses, then apply the
// book's saved raw values (manifest defaults fill the rest).
function renderBookEngineParams(engineId, values) {
  const host = $('bookEngineParams');
  if (!host) return;
  renderParamGrid(host, bookParamSpecs(engines.find((e) => e.id === engineId)), 'book-param-');
  if (!values) return;
  for (const el of host.querySelectorAll('[data-param][data-type]')) {
    const key = el.dataset.param;
    if (!(key in values)) continue;
    if (el.dataset.type === 'bool') el.checked = String(values[key]) === 'true';
    else el.value = values[key];
  }
}

function openBook(book) {
  currentBook = book;
  bookDraft = cloneBook(book);
  if (!bookDraft.chapters.length) bookDraft.chapters.push(newBookChapter());
  $('bookEditor').hidden = false;
  $('bookTitle').value = book.name;
  fillBookPickers(book, $('bookEngine'), $('bookVoice'), $('bookPreset'));
  renderBookEngineParams(bookEngineId(), bookDraft.params);
  $('bookParagraphGap').value = book.paragraph_gap_ms;
  $('bookChapterGap').value = book.chapter_gap_ms;
  $('bookSynthStatus').textContent = '';
  $('bookSynthProgress').hidden = true;
  renderBookChapters();
  renderBookExport();
  $('bookEditor').scrollIntoView({ behavior: 'smooth', block: 'start' });
}

function closeBookEditor() {
  currentBook = null;
  bookDraft = null;
  $('bookEditor').hidden = true;
  $('bookChapters').innerHTML = '';
  $('bookEngineParams').innerHTML = '';
  $('bookExportResult').hidden = true;
  $('bookSynthStatus').textContent = '';
  $('bookSynthProgress').hidden = true;
  $('bookSegAudio').pause();
  $('bookSegAudio').removeAttribute('src');
  const preview = $('bookPreviewAudio');
  preview.pause();
  if (preview.dataset.url) {
    URL.revokeObjectURL(preview.dataset.url);
    delete preview.dataset.url;
  }
  preview.removeAttribute('src');
}

function syncBookMeta() {
  if (!bookDraft) return;
  const totals = bookTotals(bookDraft);
  $('bookMeta').textContent =
    `${t('audiobooks.chapters', { n: totals.chapters })} · ` +
    `${t('audiobooks.segments', { n: totals.segments })} · ${fmtDur(totals.duration)}`;
}

function renderBookChapters() {
  if (!bookDraft) return;
  const host = $('bookChapters');
  host.innerHTML = '';
  bookDraft.chapters.forEach((chapter, index) => {
    host.appendChild(bookChapterCard(chapter, index));
  });
  syncBookMeta();
}

function bookStatusLabel(status) {
  const key = 'audiobooks.status.' + (status || 'pending');
  const label = t(key);
  return label === key ? status : label;
}

function bookChapterCard(chapter, index) {
  const card = document.createElement('div');
  card.className = 'book-chapter';
  card.dataset.id = chapter.id;

  const head = document.createElement('div');
  head.className = 'book-chapter-head';
  head.innerHTML = `
    <span class="badge">${index + 1}</span>
    <input class="book-chapter-title" type="text" data-i18n-ph="audiobooks.chapter.ph" />
    <div class="book-seg-actions">
      <button class="ghost small ch-up" type="button" title="${esc(t('audiobooks.move_up'))}"${index === 0 ? ' disabled' : ''}>↑</button>
      <button class="ghost small ch-down" type="button" title="${esc(t('audiobooks.move_down'))}"${index === bookDraft.chapters.length - 1 ? ' disabled' : ''}>↓</button>
      <button class="ghost small ch-add" type="button" title="${esc(t('audiobooks.segment.add'))}">＋</button>
      <button class="ghost small danger ch-del" type="button" title="${esc(t('ui.delete'))}">×</button>
    </div>`;
  head.querySelector('.book-chapter-title').value = chapter.title || '';
  applyI18n(head);
  card.appendChild(head);

  const list = document.createElement('div');
  list.className = 'book-seg-list';
  chapter.segments.forEach((segment, segmentIndex) => {
    list.appendChild(bookSegmentRow(segment, index, segmentIndex));
  });
  card.appendChild(list);

  head.querySelector('.ch-up').onclick = () => mutateBook(() => {
    [bookDraft.chapters[index - 1], bookDraft.chapters[index]] =
      [bookDraft.chapters[index], bookDraft.chapters[index - 1]];
  });
  head.querySelector('.ch-down').onclick = () => mutateBook(() => {
    [bookDraft.chapters[index + 1], bookDraft.chapters[index]] =
      [bookDraft.chapters[index], bookDraft.chapters[index + 1]];
  });
  head.querySelector('.ch-add').onclick = () => mutateBook(() => {
    bookDraft.chapters[index].segments.push(newBookSegment());
  });
  head.querySelector('.ch-del').onclick = async () => {
    const yes = await confirmAction(t('audiobooks.chapter.delete_confirm'), {
      title: t('audiobooks.chapter.delete'),
      okText: t('ui.delete'),
    });
    if (!yes) return;
    mutateBook(() => {
      bookDraft.chapters.splice(index, 1);
      if (!bookDraft.chapters.length) bookDraft.chapters.push(newBookChapter());
    });
  };
  return card;
}

function newBookChapter() {
  return { id: bookNewId('c'), title: '', segments: [] };
}

function newBookSegment() {
  return {
    id: bookNewId('s'),
    text: '',
    voice_id: '',
    trim: true,
    gain_db: 0,
    tts_path: '',
    tts_duration: 0,
    status: 'pending',
  };
}

function bookSegmentRow(segment, chapterIndex, index) {
  const row = document.createElement('div');
  row.className = 'book-seg';
  row.dataset.id = segment.id;
  const statusClass = segment.status === 'done'
    ? 'ok'
    : segment.status === 'failed' ? 'warn' : '';
  row.innerHTML = `
    <div class="book-seg-head">
      <span class="seg-index">${index + 1}</span>
      <span class="pill ${statusClass}">${esc(bookStatusLabel(segment.status))}</span>
      <span class="hint">${segment.tts_duration ? fmtDur(segment.tts_duration) : ''}</span>
      <div class="book-seg-actions">
        <button class="ghost small seg-preview" type="button" title="${esc(t('audiobooks.segment.preview'))}">🎧</button>
        <button class="ghost small seg-play" type="button" title="${esc(t('audiobooks.segment.play'))}"${segment.tts_path ? '' : ' hidden'}>▶</button>
        <button class="ghost small seg-rerun" type="button" title="${esc(t('audiobooks.segment.rerun'))}">↻</button>
        <button class="ghost small seg-up" type="button" title="${esc(t('audiobooks.move_up'))}"${index === 0 ? ' disabled' : ''}>↑</button>
        <button class="ghost small seg-down" type="button" title="${esc(t('audiobooks.move_down'))}"${index === chapter_segment_count(chapterIndex) - 1 ? ' disabled' : ''}>↓</button>
        <button class="ghost small seg-copy" type="button" title="${esc(t('audiobooks.segment.duplicate'))}">⧉</button>
        <button class="ghost small danger seg-del" type="button" title="${esc(t('ui.delete'))}">×</button>
      </div>
    </div>
    <textarea class="book-seg-text" rows="2" data-i18n-ph="audiobooks.segment.ph"></textarea>
    <div class="book-seg-controls">
      <label>${esc(t('audiobooks.segment.voice'))} <select class="book-seg-voice"></select></label>
      <label class="switch">
        <input class="book-seg-trim" type="checkbox"${segment.trim ? ' checked' : ''} />
        <span>${esc(t('audiobooks.segment.trim'))}</span>
      </label>
      <label>${esc(t('audiobooks.segment.gain'))} <input class="book-seg-gain" type="number" min="-24" max="24" step="0.5" value="${Number(segment.gain_db) || 0}" /></label>
    </div>`;
  applyI18n(row);
  row.querySelector('.book-seg-text').value = segment.text || '';
  const voice = row.querySelector('.book-seg-voice');
  fillBookVoiceSelect(voice, bookEngineId(), segment.voice_id, 'audiobooks.segment.voice.default');

  row.querySelector('.seg-preview').onclick = (e) => previewSegment(chapterIndex, index, e.currentTarget);
  row.querySelector('.seg-play').onclick = () => playBookSegment(segment.id);
  row.querySelector('.seg-rerun').onclick = () => synthesizeBook([segment.id]);
  row.querySelector('.seg-up').onclick = () => mutateBook(() => {
    const segments = bookDraft.chapters[chapterIndex].segments;
    [segments[index - 1], segments[index]] = [segments[index], segments[index - 1]];
  });
  row.querySelector('.seg-down').onclick = () => mutateBook(() => {
    const segments = bookDraft.chapters[chapterIndex].segments;
    [segments[index + 1], segments[index]] = [segments[index], segments[index + 1]];
  });
  row.querySelector('.seg-copy').onclick = () => mutateBook(() => {
    const segments = bookDraft.chapters[chapterIndex].segments;
    const copy = cloneBook(segments[index]);
    copy.id = bookNewId('s');
    copy.tts_path = '';
    copy.tts_duration = 0;
    copy.status = 'pending';
    segments.splice(index + 1, 0, copy);
  });
  row.querySelector('.seg-del').onclick = () => mutateBook(() => {
    bookDraft.chapters[chapterIndex].segments.splice(index, 1);
  });
  return row;
}

function chapter_segment_count(chapterIndex) {
  return (bookDraft.chapters[chapterIndex]?.segments || []).length;
}

// Read the DOM back into the draft. Structural edits call this first, so a
// chapter added while the user was typing does not discard the text.
function collectBookEditor() {
  if (!bookDraft) return;
  bookDraft.name = $('bookTitle').value;
  bookDraft.engine_id = $('bookEngine').value;
  bookDraft.voice_id = $('bookVoice').value;
  bookDraft.params = collectParams('bookEngineParams');
  bookDraft.effect_preset = $('bookPreset').value;
  bookDraft.paragraph_gap_ms = Math.max(0, Number($('bookParagraphGap').value) || 0);
  bookDraft.chapter_gap_ms = Math.max(0, Number($('bookChapterGap').value) || 0);

  const previous = new Map();
  for (const chapter of bookDraft.chapters) {
    for (const segment of chapter.segments) previous.set(segment.id, segment);
  }
  bookDraft.chapters = [...document.querySelectorAll('#bookChapters .book-chapter')].map((el) => {
    const segments = [...el.querySelectorAll('.book-seg')].map((row) => ({
      ...(previous.get(row.dataset.id) || {}),
      id: row.dataset.id,
      text: row.querySelector('.book-seg-text').value,
      voice_id: row.querySelector('.book-seg-voice').value,
      trim: row.querySelector('.book-seg-trim').checked,
      gain_db: Number(row.querySelector('.book-seg-gain').value) || 0,
    }));
    return {
      id: el.dataset.id,
      title: el.querySelector('.book-chapter-title').value,
      segments,
    };
  });
}

function mutateBook(fn) {
  collectBookEditor();
  fn(bookDraft);
  renderBookChapters();
}

function bookBody() {
  return {
    name: bookDraft.name,
    engine_id: bookDraft.engine_id,
    voice_id: bookDraft.voice_id,
    params: bookDraft.params,
    effect_preset: bookDraft.effect_preset,
    paragraph_gap_ms: bookDraft.paragraph_gap_ms,
    chapter_gap_ms: bookDraft.chapter_gap_ms,
    chapters: bookDraft.chapters.map((chapter) => ({
      id: chapter.id,
      title: chapter.title,
      segments: chapter.segments.map((segment) => ({
        id: segment.id,
        text: segment.text,
        voice_id: segment.voice_id,
        trim: segment.trim,
        gain_db: segment.gain_db,
      })),
    })),
  };
}

async function saveBook(silent = false) {
  if (!currentBook || !bookDraft) return null;
  collectBookEditor();
  const saved = await api(`/api/audiobooks/${encodeURIComponent(currentBook.id)}`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(bookBody()),
  });
  currentBook = saved;
  bookDraft = cloneBook(saved);
  fillBookPickers(saved, $('bookEngine'), $('bookVoice'), $('bookPreset'));
  renderBookEngineParams(bookEngineId(), bookDraft.params);
  $('bookTitle').value = saved.name;
  $('bookParagraphGap').value = saved.paragraph_gap_ms;
  $('bookChapterGap').value = saved.chapter_gap_ms;
  renderBookChapters();
  renderBookExport();
  if (!silent) toast(t('audiobooks.saved'));
  await loadAudiobooks();
  return saved;
}

async function reloadCurrentBook() {
  if (!currentBook) return;
  currentBook = await api(`/api/audiobooks/${encodeURIComponent(currentBook.id)}`);
  bookDraft = cloneBook(currentBook);
  fillBookPickers(currentBook, $('bookEngine'), $('bookVoice'), $('bookPreset'));
  renderBookEngineParams(bookEngineId(), bookDraft.params);
  $('bookTitle').value = currentBook.name;
  $('bookParagraphGap').value = currentBook.paragraph_gap_ms;
  $('bookChapterGap').value = currentBook.chapter_gap_ms;
  renderBookChapters();
  renderBookExport();
}

function renderBookExport() {
  if (!currentBook) return;
  const exports = currentBook.exports || [];
  const host = $('bookExportLinks');
  host.innerHTML = '';
  $('bookExportResult').hidden = exports.length === 0;
  const stem = (currentBook.name || 'audiobook').replace(/[\\/:*?"<>|]+/g, '_');
  const url = (name) => `/api/audiobooks/${encodeURIComponent(currentBook.id)}/files/${encodeURIComponent(name)}?v=${currentBook.updated_at}`;
  for (const item of exports) {
    const link = document.createElement('a');
    link.className = 'hint';
    link.href = url(item.name);
    link.download = exportDownloadName(stem, item);
    link.textContent = exportLabel(item);
    host.appendChild(link);
  }
}

function exportLabel(item) {
  const kind = item.kind === 'zip'
    ? t('audiobooks.export.zip')
    : (item.kind || '').toUpperCase();
  return `${kind} · ${item.title || item.name}`;
}

function exportDownloadName(stem, item) {
  const ext = item.name.split('.').pop() || item.kind;
  if (item.name.startsWith('book')) return `${stem}.${ext}`;
  const title = (item.title || item.name).replace(/[\\/:*?"<>|]+/g, '_');
  return `${stem} - ${title}.${ext}`;
}

async function previewSegment(chapterIndex, index, button) {
  if (!currentBook || !bookDraft) return;
  collectBookEditor();
  const segment = bookDraft.chapters[chapterIndex]?.segments[index];
  if (!segment || !segment.text.trim()) {
    toast(t('audiobooks.segment.preview_empty'), true);
    return;
  }
  if (!bookDraft.engine_id) {
    toast(t('audiobooks.synth.no_engine'), true);
    return;
  }
  const label = button.textContent;
  button.disabled = true;
  button.textContent = '…';
  try {
    const res = await apiFetch(
      `/api/audiobooks/${encodeURIComponent(currentBook.id)}/preview`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          text: segment.text,
          // A freshly imported book is saved without an engine; preview
          // with the editor's unsaved picks so the first audition works.
          engine_id: bookDraft.engine_id,
          voice_id: segment.voice_id || bookDraft.voice_id,
          params: bookDraft.params,
          trim: segment.trim,
          gain_db: segment.gain_db,
        }),
      },
    );
    if (!res.ok) {
      const body = await res.json().catch(() => ({}));
      throw new Error(body.error || res.statusText || ('HTTP ' + res.status));
    }
    const blob = await res.blob();
    const player = $('bookPreviewAudio');
    if (player.dataset.url) URL.revokeObjectURL(player.dataset.url);
    const url = URL.createObjectURL(blob);
    player.dataset.url = url;
    player.src = url;
    pauseOtherAudio(player);
    await player.play();
  } catch (e) {
    toast(t('audiobooks.segment.preview_failed') + e.message, true);
  } finally {
    button.disabled = false;
    button.textContent = label;
  }
}

async function synthesizeBook(only = []) {
  if (!currentBook || bookSynthJobId) return;
  try {
    await saveBook(true);
  } catch (e) {
    toast(t('audiobooks.save_failed') + e.message, true);
    return;
  }
  const fd = new FormData();
  for (const id of only) fd.append('segment', id);
  const progress = $('bookSynthProgress');
  const status = $('bookSynthStatus');
  progress.hidden = false;
  progress.value = 0;
  status.textContent = t('audiobooks.synth.starting');
  $('bookSynthesize').disabled = true;
  try {
    const result = await runJob(
      `/api/audiobooks/${encodeURIComponent(currentBook.id)}/synthesize`,
      fd,
      {
        started: ({ id }) => {
          bookSynthJobId = id;
          $('bookSynthCancel').hidden = false;
        },
        stage: (e) => { status.textContent = e.message; },
        progress: (e) => { progress.value = e.value; },
      },
    );
    status.textContent = result.cancelled
      ? t('audiobooks.synth.cancelled')
      : t('audiobooks.synth.done');
    await reloadCurrentBook();
    await loadAudiobooks();
  } catch (e) {
    status.textContent = t('audiobooks.synth.failed') + e.message;
  } finally {
    bookSynthJobId = null;
    $('bookSynthesize').disabled = false;
    $('bookSynthCancel').hidden = true;
  }
}

async function cancelBookSynth() {
  if (!bookSynthJobId) return;
  $('bookSynthCancel').disabled = true;
  try {
    await cancelJob(bookSynthJobId);
  } catch (e) {
    toast(t('ui.failed') + e.message, true);
  } finally {
    $('bookSynthCancel').disabled = false;
  }
}

async function exportBook() {
  if (!currentBook) return;
  try {
    await saveBook(true);
  } catch (e) {
    toast(t('audiobooks.save_failed') + e.message, true);
    return;
  }
  const dialog = await showDialog({
    title: t('audiobooks.export.title'),
    message: ffmpegAvailable
      ? t('audiobooks.export.hint')
      : t('audiobooks.export.hint_no_ffmpeg'),
    okText: t('audiobooks.export.run'),
    fields: [{
      type: 'select',
      name: 'format',
      label: t('audiobooks.export.format'),
      value: 'mp3',
      options: [
        { value: 'mp3', label: t('audiobooks.export.mp3') },
        { value: 'mp3-split', label: t('audiobooks.export.mp3_split') },
        { value: 'm4b', label: t('audiobooks.export.m4b') },
        { value: 'wav', label: t('audiobooks.export.wav') },
      ],
    }, {
      type: 'select',
      name: 'bitrate',
      label: t('audiobooks.export.bitrate'),
      value: '128',
      // The segment cache is 128 kbps, so a higher export bitrate would only
      // re-encode it. Lower values are for distribution copies.
      options: [16, 24, 32, 48, 64, 96, 128].map((kbps) => ({
        value: String(kbps),
        label: `${kbps} kbps`,
      })),
      hint: t('audiobooks.export.bitrate_hint'),
    }],
  });
  if (!dialog || !dialog.ok) return;
  const format = dialog.values.format || 'mp3';
  const fd = new FormData();
  fd.append('format', format);
  fd.append('bitrate', dialog.values.bitrate || '128');
  const progress = $('bookSynthProgress');
  const status = $('bookSynthStatus');
  const button = $('bookExport');
  progress.hidden = false;
  progress.value = 0;
  status.textContent = t('audiobooks.export.starting');
  button.disabled = true;
  try {
    const result = await runJob(
      `/api/audiobooks/${encodeURIComponent(currentBook.id)}/export`,
      fd,
      {
        stage: (e) => { status.textContent = e.message; },
        progress: (e) => { progress.value = e.value; },
      },
    );
    status.textContent = result.cancelled
      ? t('audiobooks.synth.cancelled')
      : t('audiobooks.export.done');
    await reloadCurrentBook();
    await loadAudiobooks();
    toast(t('audiobooks.export.done'));
  } catch (e) {
    status.textContent = t('audiobooks.export.failed') + e.message;
  } finally {
    button.disabled = false;
  }
}

function playBookSegment(segmentId) {
  if (!currentBook || !segmentId) return;
  const player = $('bookSegAudio');
  if (player.dataset.segment === segmentId && !player.paused) {
    player.pause();
    return;
  }
  player.dataset.segment = segmentId;
  player.src = `/api/audiobooks/${encodeURIComponent(currentBook.id)}/segments/${encodeURIComponent(segmentId)}/audio`;
  pauseOtherAudio(player);
  player.play().catch(() => toast(t('ui.failed'), true));
}

async function deleteBook(book) {
  if (!(await confirmAction(t('audiobooks.delete_confirm').replace('{name}', book.name)))) return;
  try {
    await api(`/api/audiobooks/${encodeURIComponent(book.id)}`, { method: 'DELETE' });
    toast(t('audiobooks.deleted'));
    if (currentBook && currentBook.id === book.id) closeBookEditor();
    await loadAudiobooks();
  } catch (e) {
    toast(t('ui.failed') + e.message, true);
  }
}

async function createBook() {
  const name = $('bookName').value.trim() || t('audiobooks.default_name');
  const button = $('bookCreate');
  button.disabled = true;
  $('bookCreateHint').textContent = t('audiobooks.creating');
  try {
    const book = await api('/api/audiobooks', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name,
        engine_id: $('bookNewEngine').value,
        voice_id: $('bookNewVoice').value,
      }),
    });
    $('newBookCard').hidden = true;
    $('bookName').value = '';
    await loadAudiobooks();
    openBook(book);
  } catch (e) {
    toast(t('ui.failed') + e.message, true);
  } finally {
    button.disabled = false;
    $('bookCreateHint').textContent = '';
  }
}

// ---------------------------------------------------------------- import

// Decode a local text file. UTF-8 and GB18030 decoders ship with browsers;
// UTF-16 without a BOM is detected from the NUL byte pattern.
async function readTextFile(file) {
  const buf = new Uint8Array(await file.arrayBuffer());
  const decode = (encoding, bytes = buf) => {
    try {
      return new TextDecoder(encoding).decode(bytes);
    } catch (_) {
      return null;
    }
  };
  if (buf.length >= 3 && buf[0] === 0xef && buf[1] === 0xbb && buf[2] === 0xbf) {
    return decode('utf-8', buf.subarray(3)) ?? '';
  }
  if (buf.length >= 2 && buf[0] === 0xff && buf[1] === 0xfe) {
    return decode('utf-16le', buf.subarray(2)) ?? decode('utf-8') ?? '';
  }
  if (buf.length >= 2 && buf[0] === 0xfe && buf[1] === 0xff) {
    return decode('utf-16be', buf.subarray(2)) ?? decode('utf-8') ?? '';
  }
  const sample = buf.subarray(0, Math.min(buf.length, 4096));
  let zerosEven = 0;
  let zerosOdd = 0;
  for (let i = 0; i < sample.length; i += 1) {
    if (sample[i] !== 0) continue;
    if (i % 2 === 0) zerosEven += 1;
    else zerosOdd += 1;
  }
  if (zerosOdd > sample.length / 4) return decode('utf-16le') ?? '';
  if (zerosEven > sample.length / 4) return decode('utf-16be') ?? '';
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(buf);
  } catch (_) {
    // GB18030 covers GBK/GB2312, the common legacy Chinese encodings.
    return decode('gb18030') ?? new TextDecoder('utf-8').decode(buf);
  }
}

async function parseBookText(file, skipFrontMatter) {
  const text = await readTextFile(file);
  if (!text.trim()) throw new Error(t('audiobooks.import.empty_file'));
  const title = file.name
    .replace(/\.[^.]+$/, '')
    .replace(/[_\-\s]*(全文|全本|完本|精校版)$/, '')
    .trim();
  const parsed = await api('/api/audiobooks/parse', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ text, title, skip_front_matter: !!skipFrontMatter }),
  });
  if (!parsed.chapters || !parsed.chapters.length) {
    throw new Error(t('audiobooks.import.no_chapters'));
  }
  return parsed;
}

function chaptersFromParsed(parsed) {
  return parsed.chapters.map((chapter) => ({
    id: bookNewId('c'),
    title: chapter.title || '',
    segments: (chapter.segments || []).map((text) => ({ ...newBookSegment(), text })),
  }));
}

async function pickBookFile(withMode) {
  const fields = [
    { type: 'file', name: 'file', accept: '.txt,text/plain', label: t('audiobooks.import.file') },
    {
      type: 'checkbox',
      name: 'skip_front_matter',
      label: t('audiobooks.import.skip_front'),
      value: true,
    },
  ];
  if (withMode) {
    fields.push({
      type: 'select',
      name: 'mode',
      label: t('audiobooks.import.mode'),
      value: 'replace',
      options: [
        { value: 'replace', label: t('audiobooks.import.mode.replace') },
        { value: 'append', label: t('audiobooks.import.mode.append') },
      ],
    });
  }
  const res = await showDialog({
    title: t('audiobooks.import.title'),
    message: t('audiobooks.import.hint'),
    okText: t('audiobooks.import.run'),
    fields,
  });
  if (!res || !res.ok) return null;
  if (!res.values.file) {
    toast(t('audiobooks.import.need_file'), true);
    return null;
  }
  return res.values;
}

function isUntitledBook(name) {
  const value = (name || '').trim();
  return !value || value === t('audiobooks.default_name');
}

async function importNewBook() {
  const picked = await pickBookFile(false);
  if (!picked) return;
  const button = $('importBookBtn');
  button.disabled = true;
  try {
    const parsed = await parseBookText(picked.file, picked.skip_front_matter);
    const name = parsed.title || t('audiobooks.default_name');
    const book = await api('/api/audiobooks', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name, engine_id: '', voice_id: '' }),
    });
    const saved = await api(`/api/audiobooks/${encodeURIComponent(book.id)}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ chapters: chaptersFromParsed(parsed) }),
    });
    toast(t('audiobooks.import.done', {
      chapters: saved.chapters.length,
      segments: parsed.segments,
    }));
    await loadAudiobooks();
    openBook(saved);
  } catch (e) {
    toast(t('audiobooks.import.failed') + e.message, true);
  } finally {
    button.disabled = false;
  }
}

async function importIntoBook() {
  if (!currentBook || !bookDraft) return;
  const picked = await pickBookFile(true);
  if (!picked) return;
  const button = $('bookImport');
  button.disabled = true;
  try {
    const parsed = await parseBookText(picked.file, picked.skip_front_matter);
    collectBookEditor();
    const chapters = chaptersFromParsed(parsed);
    if (picked.mode === 'append') bookDraft.chapters.push(...chapters);
    else bookDraft.chapters = chapters;
    if (isUntitledBook(bookDraft.name)) {
      bookDraft.name = parsed.title;
      $('bookTitle').value = parsed.title;
    }
    renderBookChapters();
    await saveBook(true);
    toast(t('audiobooks.import.done', {
      chapters: parsed.chapters.length,
      segments: parsed.segments,
    }));
  } catch (e) {
    toast(t('audiobooks.import.failed') + e.message, true);
  } finally {
    button.disabled = false;
  }
}

$('newBookBtn').onclick = () => {
  $('newBookCard').hidden = false;
  fillBookPickers({ engine_id: '', voice_id: '' }, $('bookNewEngine'), $('bookNewVoice'));
  $('bookCreateHint').textContent = '';
};
$('bookNewEngine').onchange = () => {
  fillBookVoiceSelect($('bookNewVoice'), $('bookNewEngine').value, '', 'audiobooks.voice.default');
};
$('bookEngine').onchange = () => {
  if (!bookDraft) return;
  // Keep the text typed so far; the select already holds the new engine.
  collectBookEditor();
  // A voice survives a switch only when the new engine offers it: saved
  // profiles for cloning engines, preset speakers for preset-voice engines.
  const offered = new Set(
    engineVoiceOptions(engines.find((e) => e.id === bookDraft.engine_id)).map((o) => o.value));
  if (bookDraft.voice_id && !offered.has(bookDraft.voice_id)) bookDraft.voice_id = '';
  for (const chapter of bookDraft.chapters) {
    for (const segment of chapter.segments) {
      if (segment.voice_id && !offered.has(segment.voice_id)) segment.voice_id = '';
    }
  }
  fillBookVoiceSelect($('bookVoice'), bookDraft.engine_id, bookDraft.voice_id, 'audiobooks.voice.default');
  // Parameters are engine-specific: rebuild the grid from the new manifest
  // defaults instead of carrying the old engine's values.
  bookDraft.params = {};
  renderBookEngineParams(bookDraft.engine_id, null);
  renderBookChapters();
};
$('bookCreateCancel').onclick = () => {
  $('newBookCard').hidden = true;
  $('bookName').value = '';
};
$('bookCreate').onclick = createBook;
$('bookSave').onclick = () => {
  saveBook().catch((e) => toast(t('audiobooks.save_failed') + e.message, true));
};
$('importBookBtn').onclick = importNewBook;
$('bookImport').onclick = importIntoBook;
$('bookSynthesize').onclick = () => synthesizeBook();
$('bookSynthCancel').onclick = cancelBookSynth;
$('bookExport').onclick = exportBook;
$('bookDelete').onclick = () => {
  if (currentBook) deleteBook(currentBook);
};
$('bookClose').onclick = closeBookEditor;
$('bookAddChapter').onclick = () => mutateBook(() => {
  bookDraft.chapters.push(newBookChapter());
});
