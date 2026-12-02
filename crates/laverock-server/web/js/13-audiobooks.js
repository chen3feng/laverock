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

// Speech engines, saved voices and effect presets. The empty value means
// "engine default" / "no chain". A stale saved choice is kept as an option
// so opening the editor never silently rewrites it.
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

  voiceSel.innerHTML = '';
  const none = document.createElement('option');
  none.value = '';
  none.textContent = t('audiobooks.voice.default');
  voiceSel.appendChild(none);
  for (const p of profiles) {
    const o = document.createElement('option');
    o.value = p.id;
    o.textContent = p.name;
    voiceSel.appendChild(o);
  }
  if (book.voice_id) {
    if (!profiles.some((p) => p.id === book.voice_id)) {
      const o = document.createElement('option');
      o.value = book.voice_id;
      o.textContent = book.voice_id;
      voiceSel.appendChild(o);
    }
    voiceSel.value = book.voice_id;
  }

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

function openBook(book) {
  currentBook = book;
  bookDraft = cloneBook(book);
  if (!bookDraft.chapters.length) bookDraft.chapters.push(newBookChapter());
  $('bookEditor').hidden = false;
  $('bookTitle').value = book.name;
  fillBookPickers(book, $('bookEngine'), $('bookVoice'), $('bookPreset'));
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
  $('bookExportResult').hidden = true;
  $('bookSynthStatus').textContent = '';
  $('bookSynthProgress').hidden = true;
  $('bookSegAudio').pause();
  $('bookSegAudio').removeAttribute('src');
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
  const none = document.createElement('option');
  none.value = '';
  none.textContent = t('audiobooks.segment.voice.default');
  voice.appendChild(none);
  for (const p of profiles) {
    const o = document.createElement('option');
    o.value = p.id;
    o.textContent = p.name;
    voice.appendChild(o);
  }
  if (segment.voice_id && !profiles.some((p) => p.id === segment.voice_id)) {
    const o = document.createElement('option');
    o.value = segment.voice_id;
    o.textContent = segment.voice_id;
    voice.appendChild(o);
  }
  voice.value = segment.voice_id || '';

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
  $('bookTitle').value = currentBook.name;
  $('bookParagraphGap').value = currentBook.paragraph_gap_ms;
  $('bookChapterGap').value = currentBook.chapter_gap_ms;
  renderBookChapters();
  renderBookExport();
}

function renderBookExport() {
  if (!currentBook) return;
  const exports = currentBook.exports || [];
  const wav = exports.find((e) => e.name === 'book.wav');
  const mp3 = exports.find((e) => e.name === 'book.mp3');
  $('bookExportResult').hidden = !wav && !mp3;
  const stem = (currentBook.name || 'audiobook').replace(/[\\/:*?"<>|]+/g, '_');
  const url = (name) => `/api/audiobooks/${encodeURIComponent(currentBook.id)}/files/${encodeURIComponent(name)}?v=${currentBook.updated_at}`;
  const wavLink = $('bookExportWavLink');
  wavLink.hidden = !wav;
  if (wav) {
    wavLink.href = url('book.wav');
    wavLink.download = `${stem}.wav`;
  }
  const mp3Link = $('bookExportMp3Link');
  mp3Link.hidden = !mp3;
  if (mp3) {
    mp3Link.href = url('book.mp3');
    mp3Link.download = `${stem}.mp3`;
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

async function exportBook(format) {
  if (!currentBook) return;
  try {
    await saveBook(true);
  } catch (e) {
    toast(t('audiobooks.save_failed') + e.message, true);
    return;
  }
  const fd = new FormData();
  fd.append('format', format);
  const progress = $('bookSynthProgress');
  const status = $('bookSynthStatus');
  progress.hidden = false;
  progress.value = 0;
  status.textContent = t('audiobooks.export.starting');
  $('bookExportWav').disabled = true;
  $('bookExportMp3').disabled = true;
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
    $('bookExportWav').disabled = false;
    $('bookExportMp3').disabled = false;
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

$('newBookBtn').onclick = () => {
  $('newBookCard').hidden = false;
  fillBookPickers({ engine_id: '', voice_id: '' }, $('bookNewEngine'), $('bookNewVoice'));
  $('bookCreateHint').textContent = '';
};
$('bookCreateCancel').onclick = () => {
  $('newBookCard').hidden = true;
  $('bookName').value = '';
};
$('bookCreate').onclick = createBook;
$('bookSave').onclick = () => {
  saveBook().catch((e) => toast(t('audiobooks.save_failed') + e.message, true));
};
$('bookSynthesize').onclick = () => synthesizeBook();
$('bookSynthCancel').onclick = cancelBookSynth;
$('bookExportWav').onclick = () => exportBook('wav');
$('bookExportMp3').onclick = () => exportBook('mp3');
$('bookDelete').onclick = () => {
  if (currentBook) deleteBook(currentBook);
};
$('bookClose').onclick = closeBookEditor;
$('bookAddChapter').onclick = () => mutateBook(() => {
  bookDraft.chapters.push(newBookChapter());
});
