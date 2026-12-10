// ---------------------------------------------------------------- audiobooks

// A book is an ordered list of chapters; each chapter is an ordered list of
// text segments with its own voice, trim and gain. The editor keeps a local
// draft so reordering, duplicating and deleting never hits the server until
// Save. Generated audio is cached per segment by the server.
let bookList = [];
let currentBook = null;
let bookDraft = null;
let bookSynthJobId = null;
// The book that owns the running job. A job keeps running when the editor is
// closed or another book is opened; its progress must not leak into that book.
let bookSynthBookId = null;

const cloneBook = (book) => JSON.parse(JSON.stringify(book));

function bookNewId(prefix) {
  return prefix + Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
}

// Refresh the library grid. Rebuilding the open editor is only needed when
// the language changed (localized labels); callers that just saved or finished
// a job already have the right rows and would pay a full re-render otherwise.
async function loadAudiobooks({ rerender = false } = {}) {
  if (bookDraft && rerender) collectBookEditor();
  try {
    bookList = await api('/api/audiobooks');
  } catch (e) {
    toast(t('audiobooks.load_failed') + e.message, true);
    return;
  }
  renderBookGrid();
  if (bookDraft && rerender) {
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

// Segments that still need synthesis. A batch run with no explicit targets
// skips segments that are already done, so this is also the resume count.
function bookSynthCounts(book) {
  let total = 0;
  let remaining = 0;
  for (const chapter of book.chapters || []) {
    for (const segment of chapter.segments || []) {
      if (!(segment.text || '').trim()) continue;
      total += 1;
      if (!segment.tts_path || segment.status !== 'done') remaining += 1;
    }
  }
  return { total, remaining };
}

// The draft's copy of a segment, by id.
function findBookDraftSegment(id) {
  if (!bookDraft) return null;
  for (const chapter of bookDraft.chapters) {
    for (const segment of chapter.segments) {
      if (segment.id === id) return segment;
    }
  }
  return null;
}

// Drop a segment's cached audio in the draft so the button and status pills
// match what the server will do on save. The save request never sends these
// fields; the server restores the cache when the content really is unchanged.
function markBookSegmentStale(segment) {
  if (!segment || (!segment.tts_path && segment.status === 'pending')) return false;
  segment.tts_path = '';
  segment.tts_duration = 0;
  segment.status = 'pending';
  return true;
}

// `all` invalidates every segment (engine, parameters, effect preset).
// Otherwise only segments without a voice of their own are invalidated,
// because those inherit the book's default voice.
function invalidateBookAudio({ all = false } = {}) {
  if (!bookDraft) return;
  for (const chapter of bookDraft.chapters) {
    for (const segment of chapter.segments) {
      if (all || !segment.voice_id) markBookSegmentStale(segment);
    }
  }
}

// A book-wide pronunciation change reaches every segment that has not opted
// out, exactly like a global-table change on the server.
function invalidateBookPronunciations() {
  if (!bookDraft) return;
  for (const chapter of bookDraft.chapters) {
    for (const segment of chapter.segments) {
      if (!segment.ignore_global_pronounce) markBookSegmentStale(segment);
    }
  }
  for (const row of document.querySelectorAll('#bookChapters .book-seg')) {
    const segment = findBookDraftSegment(row.dataset.id);
    if (!segment || segment.status !== 'pending') continue;
    const pill = row.querySelector('.pill');
    if (pill) {
      pill.className = 'pill';
      pill.textContent = bookStatusLabel('pending');
    }
    const duration = row.querySelector('.book-seg-head .hint');
    if (duration) duration.textContent = '';
    const play = row.querySelector('.seg-play');
    if (play) play.hidden = true;
  }
  syncBookSynthButton();
}

// Mirror the draft's book-wide table into the editor controls.
function syncBookPronunciation() {
  const list = (bookDraft && bookDraft.pronunciations) || [];
  $('bookPronText').value = formatPronunciations(list);
  $('bookPronCount').textContent = list.length ? `(${list.length})` : '';
  if (list.length) $('bookPron').open = true;
}

// A segment saved by a running job is playable right away: update the draft
// and its row in place, instead of waiting for the whole book to finish.
function applyBookSegmentDone(id, duration, path) {
  const segment = findBookDraftSegment(id);
  if (!segment) return;
  segment.tts_path = path || `segments/${id}.mp3`;
  segment.tts_duration = duration || 0;
  segment.status = 'done';
  const row = document.querySelector(
    `#bookChapters .book-seg[data-id="${CSS.escape(id)}"]`,
  );
  if (!row) return;
  const pill = row.querySelector('.pill');
  pill.className = 'pill ok';
  pill.textContent = bookStatusLabel('done');
  row.querySelector('.book-seg-head .hint').textContent =
    duration ? fmtDur(duration) : '';
  row.querySelector('.seg-play').hidden = false;
  syncBookMeta();
}

// ---------------------------------------------------------------- playback

// Only one book plays at a time. Segments are fetched from their cached MP3
// and stitched into one timeline using each segment's generated duration, so
// the seek bar and chapter jumps are relative to the whole book.
let bookPlayer = null;

const BOOK_SPEEDS = [0.75, 1, 1.25, 1.5, 2];

function bookTimeline(book) {
  const segments = [];
  const chapters = [];
  let time = 0;
  (book.chapters || []).forEach((chapter, index) => {
    chapters.push({ index, title: chapter.title || '', start: time });
    for (const segment of chapter.segments || []) {
      if (!(segment.text || '').trim()) continue;
      const duration = Number(segment.tts_duration) || 0;
      segments.push({ id: segment.id, chapter: index, start: time, duration });
      time += duration;
    }
  });
  return { segments, chapters, total: time };
}

// Playback and export need every spoken segment generated; a book with any
// pending text is still being edited.
function bookReady(book) {
  let hasText = false;
  for (const chapter of book.chapters || []) {
    for (const segment of chapter.segments || []) {
      if (!(segment.text || '').trim()) continue;
      hasText = true;
      if (!segment.tts_path || !(Number(segment.tts_duration) > 0)) return false;
    }
  }
  return hasText;
}

function fmtClock(seconds) {
  const total = Math.max(0, Math.round(Number(seconds) || 0));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const mm = h ? String(m).padStart(2, '0') : String(m);
  return `${h ? h + ':' : ''}${mm}:${String(s).padStart(2, '0')}`;
}

function bookCardEl(bookId) {
  return document.querySelector(`#bookGrid .book-card[data-id="${CSS.escape(bookId)}"]`);
}

function bookCurrentTime(player) {
  // While a seek is loading, the old audio's currentTime belongs to another
  // segment; show the requested position instead.
  if (player.pendingTime !== null) return player.pendingTime;
  const segment = player.segments[player.index];
  return segment ? segment.start + (player.audio.currentTime || 0) : 0;
}

function updateBookPlayerUI() {
  const player = bookPlayer;
  if (!player) return;
  const card = bookCardEl(player.book.id);
  if (!card) return;
  const seek = card.querySelector('.book-seek');
  const time = card.querySelector('.book-time');
  const toggle = card.querySelector('.book-play-toggle');
  const chapter = card.querySelector('.book-chapter-select');
  const speed = card.querySelector('.book-speed');
  if (!seek || !time || !toggle || !chapter || !speed) return;
  const current = bookCurrentTime(player);
  if (!player.seeking) seek.value = String(current);
  time.textContent = `${fmtClock(current)} / ${fmtClock(player.total)}`;
  toggle.textContent = player.playing ? '⏸' : '▶';
  toggle.title = t(player.playing ? 'audiobooks.pause' : 'audiobooks.play');
  const chapterIndex = player.segments[player.index]?.chapter;
  if (chapterIndex !== undefined) chapter.value = String(chapterIndex);
  speed.value = String(player.rate);
}

function resetBookPlayerCard(card, total) {
  if (!card) return;
  const seek = card.querySelector('.book-seek');
  const time = card.querySelector('.book-time');
  const toggle = card.querySelector('.book-play-toggle');
  const chapter = card.querySelector('.book-chapter-select');
  if (!seek || !time || !toggle || !chapter) return;
  seek.value = '0';
  time.textContent = `0:00 / ${fmtClock(total)}`;
  toggle.textContent = '▶';
  toggle.title = t('audiobooks.play');
  chapter.value = '0';
}

// Fetch the segment and play it from a blob URL. The plain endpoint is
// streamed without range support, which leaves the media element unable to
// seek; a blob is fully seekable, so dragging the bar and chapter jumps work.
async function setBookSegment(index, offset, play) {
  const player = bookPlayer;
  if (!player || !player.segments.length) return;
  player.index = Math.max(0, Math.min(index, player.segments.length - 1));
  const segment = player.segments[player.index];
  const token = (player.loadToken || 0) + 1;
  player.loadToken = token;
  player.pendingTime = segment.start + offset;
  let blob;
  try {
    const res = await fetch(
      `/api/audiobooks/${encodeURIComponent(player.book.id)}/segments/${encodeURIComponent(segment.id)}/audio`);
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    blob = await res.blob();
  } catch (e) {
    if (bookPlayer === player && player.loadToken === token) {
      toast(t('ui.failed') + ' ' + e.message, true);
      stopBookPlayback();
    }
    return;
  }
  // A newer seek or a stopped player makes this response stale.
  if (bookPlayer !== player || player.loadToken !== token) return;
  const audio = player.audio;
  if (player.objectUrl) URL.revokeObjectURL(player.objectUrl);
  player.objectUrl = URL.createObjectURL(blob);
  audio.src = player.objectUrl;
  audio.playbackRate = player.rate;
  if (offset > 0) {
    audio.addEventListener('loadedmetadata', () => {
      if (bookPlayer !== player) return;
      try { audio.currentTime = offset; } catch (_) { /* ignore */ }
      player.pendingTime = null;
      updateBookPlayerUI();
    }, { once: true });
  } else {
    player.pendingTime = null;
  }
  if (play) audio.play().catch(() => {});
  updateBookPlayerUI();
}

function playBook(book, autoplay = true) {
  if (!bookReady(book)) {
    toast(t('audiobooks.play.need_generate'), true);
    return;
  }
  stopBookPlayback();
  pauseOtherAudio(null);
  const timeline = bookTimeline(book);
  if (!timeline.segments.length) return;
  const audio = new Audio();
  audio.preload = 'auto';
  bookPlayer = {
    book,
    segments: timeline.segments,
    chapters: timeline.chapters,
    total: timeline.total,
    index: 0,
    audio,
    playing: false,
    rate: 1,
    seeking: false,
    objectUrl: '',
    loadToken: 0,
    pendingTime: null,
  };
  audio.onplay = () => {
    if (bookPlayer && bookPlayer.audio === audio) {
      bookPlayer.playing = true;
      updateBookPlayerUI();
    }
  };
  audio.onpause = () => {
    if (bookPlayer && bookPlayer.audio === audio) {
      bookPlayer.playing = false;
      updateBookPlayerUI();
    }
  };
  audio.ontimeupdate = () => {
    if (bookPlayer && bookPlayer.audio === audio) updateBookPlayerUI();
  };
  audio.onended = () => {
    const player = bookPlayer;
    if (!player || player.audio !== audio) return;
    if (player.index + 1 < player.segments.length) {
      setBookSegment(player.index + 1, 0, true);
    } else {
      player.playing = false;
      updateBookPlayerUI();
    }
  };
  audio.onerror = () => {
    if (!bookPlayer || bookPlayer.audio !== audio) return;
    toast(t('ui.failed'), true);
    stopBookPlayback();
  };
  setBookSegment(0, 0, autoplay);
}

function stopBookPlayback() {
  const player = bookPlayer;
  if (!player) return;
  bookPlayer = null;
  player.audio.onplay = null;
  player.audio.onpause = null;
  player.audio.ontimeupdate = null;
  player.audio.onended = null;
  player.audio.onerror = null;
  player.audio.pause();
  player.audio.removeAttribute('src');
  player.audio.load();
  if (player.objectUrl) URL.revokeObjectURL(player.objectUrl);
  resetBookPlayerCard(bookCardEl(player.book.id), player.total);
}

function toggleBookPlayback(book) {
  if (bookPlayer && bookPlayer.book.id === book.id) {
    if (bookPlayer.playing) {
      bookPlayer.audio.pause();
    } else if (bookCurrentTime(bookPlayer) >= bookPlayer.total - 0.5) {
      // Pressing play at the end starts the book over.
      setBookSegment(0, 0, true);
    } else {
      bookPlayer.audio.play().catch(() => {});
    }
    return;
  }
  playBook(book);
}

// Controls on a card that is not the active book start a paused player for
// it, so seeking or picking a chapter works before pressing play.
function ensureBookPlayer(book, autoplay = false) {
  if (!(bookPlayer && bookPlayer.book.id === book.id)) playBook(book, autoplay);
  return bookPlayer;
}

function seekBook(time, play = null) {
  const player = bookPlayer;
  if (!player) return;
  const clamped = Math.max(0, Math.min(time, player.total));
  let index = player.segments.findIndex((segment) => clamped < segment.start + segment.duration);
  if (index < 0) index = player.segments.length - 1;
  const offset = Math.max(0, clamped - player.segments[index].start);
  setBookSegment(index, offset, play === null ? player.playing : play);
}

function seekBookBy(delta) {
  if (bookPlayer) seekBook(bookCurrentTime(bookPlayer) + delta);
}

// Picking a chapter starts playback; the skip buttons keep the current
// playing/paused state.
function jumpBookChapter(index, play = null) {
  const player = bookPlayer;
  const chapter = player && player.chapters[index];
  if (chapter) seekBook(chapter.start, play);
}

function nextBookChapter() {
  const player = bookPlayer;
  if (!player) return;
  const current = player.segments[player.index]?.chapter ?? 0;
  if (current + 1 < player.chapters.length) seekBook(player.chapters[current + 1].start);
  else seekBook(player.total);
}

function prevBookChapter() {
  const player = bookPlayer;
  if (!player) return;
  const current = player.segments[player.index]?.chapter ?? 0;
  const start = player.chapters[current]?.start ?? 0;
  // Standard player behavior: restart the chapter unless already at its start.
  if (current === 0 || bookCurrentTime(player) - start > 3) seekBook(start);
  else seekBook(player.chapters[current - 1].start);
}

function bookPlayerHTML(book, totals) {
  const chapters = (book.chapters || []).map((chapter, index) => {
    const label = (chapter.title || '').trim() || t('audiobooks.chapter.n', { n: index + 1 });
    return `<option value="${index}">${esc(label)}</option>`;
  }).join('');
  const speeds = BOOK_SPEEDS.map((speed) =>
    `<option value="${speed}"${speed === 1 ? ' selected' : ''}>${speed}×</option>`).join('');
  return `
    <div class="book-player">
      <button class="ghost small book-chapter-prev" type="button" title="${esc(t('audiobooks.chapter.prev'))}">⏮</button>
      <button class="ghost small book-back" type="button" title="${esc(t('audiobooks.seek.back'))}">−15s</button>
      <button class="book-play-toggle" type="button" title="${esc(t('audiobooks.play'))}">▶</button>
      <button class="ghost small book-forward" type="button" title="${esc(t('audiobooks.seek.forward'))}">+15s</button>
      <button class="ghost small book-chapter-next" type="button" title="${esc(t('audiobooks.chapter.next'))}">⏭</button>
      <input class="book-seek" type="range" min="0" max="${totals.duration}" step="0.1" value="0" />
      <span class="book-time">0:00 / ${fmtClock(totals.duration)}</span>
      <select class="book-chapter-select" title="${esc(t('audiobooks.chapter.label'))}">${chapters}</select>
      <select class="book-speed" title="${esc(t('audiobooks.speed'))}">${speeds}</select>
    </div>`;
}

function renderBookGrid() {
  const grid = $('bookGrid');
  if (!grid) return;
  if (bookPlayer) {
    const playing = bookList.find((book) => book.id === bookPlayer.book.id);
    if (!playing || !bookReady(playing)) stopBookPlayback();
  }
  grid.innerHTML = '';
  $('booksEmpty').hidden = bookList.length > 0;
  for (const book of bookList) {
    const totals = bookTotals(book);
    const counts = bookSynthCounts(book);
    const ready = bookReady(book);
    const hint = counts.remaining > 0
      ? t('audiobooks.play.need_generate_n', { n: counts.remaining })
      : t('audiobooks.play.need_generate');
    const el = document.createElement('div');
    el.className = 'book-card';
    el.dataset.id = book.id;
    el.innerHTML = `
      <div class="book-card-head">
        <div class="book-card-info">
          <b>${esc(book.name)}</b>
          <div class="voice-meta">${esc(t('audiobooks.chapters', { n: totals.chapters }))} · ${esc(t('audiobooks.segments', { n: totals.segments }))} · ${fmtDur(totals.duration)} · ${fmtDate(book.updated_at)}</div>
        </div>
        <div class="book-card-actions">
          <button class="ghost small book-edit" type="button">${esc(t('audiobooks.edit'))}</button>
          <button class="ghost small book-export" type="button"${ready ? '' : ` disabled title="${esc(t('audiobooks.play.need_generate'))}"`}>${esc(t('audiobooks.export'))}</button>
          <button class="ghost small danger book-delete" type="button">${esc(t('ui.delete'))}</button>
        </div>
      </div>
      ${ready ? bookPlayerHTML(book, totals) : `<div class="hint">${esc(hint)}</div>`}`;
    el.querySelector('.book-edit').onclick = () => openBook(book);
    el.querySelector('.book-export').onclick = () => exportBook(book);
    el.querySelector('.book-delete').onclick = () => deleteBook(book);
    if (ready) {
      const seek = el.querySelector('.book-seek');
      const toggle = el.querySelector('.book-play-toggle');
      toggle.onclick = () => toggleBookPlayback(book);
      el.querySelector('.book-back').onclick = () => {
        if (ensureBookPlayer(book)) seekBookBy(-15);
      };
      el.querySelector('.book-forward').onclick = () => {
        if (ensureBookPlayer(book)) seekBookBy(15);
      };
      el.querySelector('.book-chapter-prev').onclick = () => {
        if (ensureBookPlayer(book)) prevBookChapter();
      };
      el.querySelector('.book-chapter-next').onclick = () => {
        if (ensureBookPlayer(book)) nextBookChapter();
      };
      seek.oninput = () => {
        const player = bookPlayer;
        if (!player || player.book.id !== book.id) return;
        player.seeking = true;
        el.querySelector('.book-time').textContent =
          `${fmtClock(Number(seek.value))} / ${fmtClock(player.total)}`;
      };
      seek.onchange = () => {
        const player = ensureBookPlayer(book);
        if (!player) return;
        player.seeking = false;
        seekBook(Number(seek.value));
      };
      el.querySelector('.book-chapter-select').onchange = (e) => {
        const player = ensureBookPlayer(book, true);
        if (player) jumpBookChapter(Number(e.currentTarget.value), true);
      };
      el.querySelector('.book-speed').onchange = (e) => {
        const player = ensureBookPlayer(book);
        if (!player) return;
        player.rate = Number(e.currentTarget.value) || 1;
        player.audio.playbackRate = player.rate;
      };
    }
    grid.appendChild(el);
  }
  updateBookPlayerUI();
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

// A segment row only shows one voice until its dropdown is opened: building
// the full option list for every row is expensive on books with thousands of
// segments, and the selected label is all the closed control displays.
function fillBookVoiceSelectPlaceholder(sel, engineId, selected, defaultLabel) {
  sel.innerHTML = '';
  const none = document.createElement('option');
  none.value = '';
  none.textContent = t(defaultLabel || 'audiobooks.voice.default');
  sel.appendChild(none);
  if (!selected) return;
  const current = document.createElement('option');
  current.value = selected;
  const option = engineVoiceOptions(engines.find((e) => e.id === engineId))
    .find((o) => o.value === selected);
  current.textContent = option ? option.label : selected;
  sel.appendChild(current);
  sel.value = selected;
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
  stopBookPlayback();
  currentBook = book;
  bookDraft = cloneBook(book);
  if (!bookDraft.chapters.length) bookDraft.chapters.push(newBookChapter());
  $('bookLibrary').hidden = true;
  $('bookEditor').hidden = false;
  $('bookTitle').value = book.name;
  fillBookPickers(book, $('bookEngine'), $('bookVoice'), $('bookPreset'));
  renderBookEngineParams(bookEngineId(), bookDraft.params);
  $('bookParagraphGap').value = book.paragraph_gap_ms;
  $('bookChapterGap').value = book.chapter_gap_ms;
  syncBookPronunciation();
  $('bookSynthStatus').textContent = '';
  $('bookSynthProgress').hidden = true;
  renderBookChapters();
  renderBookExport();
  syncBookSynthJobNotice();
  window.scrollTo({ top: 0, behavior: 'smooth' });
}

// Closing returns to the library; the two views are never shown together.
function closeBookEditor() {
  stopBookPlayback();
  if (bookLazyObserver) bookLazyObserver.disconnect();
  currentBook = null;
  bookDraft = null;
  $('bookEditor').hidden = true;
  $('bookLibrary').hidden = false;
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
  syncBookSynthButton();
}

// "Generate all" resumes: the label reports how much is left. Once every
// segment is done the same button becomes "Regenerate all", which forces a
// full re-run (e.g. after the engine model itself changed). Edits invalidate
// audio in the draft, so the button comes back when anything needs redoing.
function syncBookSynthButton() {
  const button = $('bookSynthesize');
  if (!button || !bookDraft) return;
  // A job can outlive the editor it was started from. Keep the button
  // labelled while it runs instead of leaving whatever the previous book set.
  if (bookSynthJobId) {
    button.disabled = true;
    delete button.dataset.force;
    if (currentBook && bookSynthBookId !== currentBook.id) {
      button.textContent = t('audiobooks.synthesize');
      button.title = t('audiobooks.synth.other_running', {
        name: bookSynthOtherName(),
      });
    } else {
      button.textContent = t('audiobooks.synth.running');
      button.title = '';
    }
    return;
  }
  button.title = '';
  const { total, remaining } = bookSynthCounts(bookDraft);
  if (total === 0) {
    button.textContent = t('audiobooks.synthesize');
    button.disabled = true;
    delete button.dataset.force;
  } else if (remaining === 0) {
    button.textContent = t('audiobooks.synth.regenerate_all');
    button.disabled = false;
    button.dataset.force = '1';
  } else if (remaining < total) {
    button.textContent = t('audiobooks.synth.resume', { n: remaining });
    button.disabled = false;
    delete button.dataset.force;
  } else {
    button.textContent = t('audiobooks.synthesize');
    button.disabled = false;
    delete button.dataset.force;
  }
}

function bookSynthOtherName() {
  const other = bookList.find((book) => book.id === bookSynthBookId);
  return other ? other.name : '';
}

// Opening a book while another one is generating would otherwise leave the
// status line blank and the button silently disabled; say which job is busy.
function syncBookSynthJobNotice() {
  const status = $('bookSynthStatus');
  if (!status || !bookSynthJobId || !currentBook) return;
  if (bookSynthBookId === currentBook.id) {
    status.textContent = t('audiobooks.synth.running');
  } else {
    status.textContent = t('audiobooks.synth.other_running', {
      name: bookSynthOtherName(),
    });
  }
}

function renderBookChapters() {
  if (!bookDraft) return;
  if (bookLazyObserver) bookLazyObserver.disconnect();
  const host = $('bookChapters');
  const frag = document.createDocumentFragment();
  const cards = bookDraft.chapters.map((chapter, index) => bookChapterCard(chapter, index));
  cards.forEach((card) => frag.appendChild(card));
  host.replaceChildren(frag);
  // One pass over the finished tree instead of one per row: applying the
  // translations row by row dominates the render time on long books.
  applyI18n(host);
  // Build the first chapter right away (it is what the viewport shows) and
  // leave the rest as height-reserving placeholders until they scroll near.
  if (cards.length) {
    materializeBookChapter(cards[0].querySelector('.book-seg-list'), bookDraft.chapters[0], 0);
    const sample = host.querySelector('.book-seg');
    if (sample) {
      const height = Math.round(sample.getBoundingClientRect().height);
      if (height > 0) bookRowHeight = height;
    }
  }
  for (let index = 1; index < cards.length; index += 1) {
    const list = cards[index].querySelector('.book-seg-list');
    const chapter = bookDraft.chapters[index];
    list.style.minHeight = `${chapter.segments.length * bookRowHeight}px`;
    if (bookLazyObserver) bookLazyObserver.observe(cards[index]);
  }
  syncBookMeta();
}

// Rows are the expensive part of a long book: a chapter is filled in only
// when it gets near the viewport, so opening the editor does not build tens
// of thousands of controls and leave every hover waiting on them.
function materializeBookChapter(list, chapter, index) {
  if (!list || list.dataset.rendered) return;
  list.dataset.rendered = '1';
  list.style.minHeight = '';
  const frag = document.createDocumentFragment();
  chapter.segments.forEach((segment, segmentIndex) => {
    frag.appendChild(bookSegmentRow(segment, index, segmentIndex));
  });
  list.replaceChildren(frag);
  applyI18n(list);
  // The first chapter may have been empty, leaving the estimate at its
  // default; correct the still-lazy placeholders with a real row height.
  const row = list.querySelector('.book-seg');
  if (row) {
    const height = Math.round(row.getBoundingClientRect().height);
    if (height > 0 && height !== bookRowHeight) {
      bookRowHeight = height;
      for (const other of document.querySelectorAll('#bookChapters .book-seg-list:not([data-rendered])')) {
        const otherChapter = bookDraft && bookDraft.chapters[Number(other.dataset.chapterIndex)];
        if (otherChapter) other.style.minHeight = `${otherChapter.segments.length * bookRowHeight}px`;
      }
    }
  }
}

let bookLazyObserver = null;
let bookRowHeight = 150;
if (typeof IntersectionObserver === 'function') {
  bookLazyObserver = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      bookLazyObserver.unobserve(entry.target);
      const list = entry.target.querySelector('.book-seg-list');
      const index = list ? Number(list.dataset.chapterIndex) : -1;
      const chapter = bookDraft && bookDraft.chapters[index];
      if (list && chapter) materializeBookChapter(list, chapter, index);
    }
  }, { rootMargin: '1500px 0px' });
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
  card.appendChild(head);

  const list = document.createElement('div');
  list.className = 'book-seg-list';
  list.dataset.chapterIndex = index;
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
    pronunciations: [],
    ignore_global_pronounce: false,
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
    <details class="book-seg-pron"${(segment.pronunciations || []).length || segment.ignore_global_pronounce ? ' open' : ''}>
      <summary><span data-i18n="audiobooks.segment.pronounce">发音替换</span> <span class="hint book-seg-pron-count"></span></summary>
    </details>
    <div class="book-seg-controls">
      <label>${esc(t('audiobooks.segment.voice'))} <select class="book-seg-voice"></select></label>
      <label class="switch">
        <input class="book-seg-trim" type="checkbox"${segment.trim ? ' checked' : ''} />
        <span>${esc(t('audiobooks.segment.trim'))}</span>
      </label>
      <label>${esc(t('audiobooks.segment.gain'))} <input class="book-seg-gain" type="number" min="-24" max="24" step="0.5" value="${Number(segment.gain_db) || 0}" /></label>
    </div>`;
  row.querySelector('.book-seg-text').value = segment.text || '';
  row.querySelector('.book-seg-pron-count').textContent =
    (segment.pronunciations || []).length ? `(${segment.pronunciations.length})` : '';
  const voice = row.querySelector('.book-seg-voice');
  fillBookVoiceSelectPlaceholder(
    voice, bookEngineId(), segment.voice_id, 'audiobooks.segment.voice.default');
  // Populate the real option list only when the user reaches for this row.
  const fillVoices = () => {
    if (voice.dataset.filled) return;
    voice.dataset.filled = '1';
    fillBookVoiceSelect(
      voice, bookEngineId(), voice.value, 'audiobooks.segment.voice.default');
  };
  voice.addEventListener('focus', fillVoices);
  voice.addEventListener('pointerdown', fillVoices);

  // Editing anything that affects the spoken audio marks this segment stale in
  // the draft, so "Generate all" re-enables without a manual save first.
  const markStale = () => {
    const draftSegment = findBookDraftSegment(segment.id);
    if (markBookSegmentStale(draftSegment)) {
      const pill = row.querySelector('.pill');
      pill.className = 'pill';
      pill.textContent = bookStatusLabel('pending');
      row.querySelector('.book-seg-head .hint').textContent = '';
      row.querySelector('.seg-play').hidden = true;
    }
    // Text going empty (or coming back) also changes the total, so always
    // refresh the button, not only when cached audio was dropped.
    syncBookSynthButton();
  };
  row.querySelector('.book-seg-text').addEventListener('input', markStale);
  voice.addEventListener('change', markStale);
  row.querySelector('.book-seg-trim').addEventListener('change', markStale);
  row.querySelector('.book-seg-gain').addEventListener('input', markStale);

  // The pronunciation editor is bulky (a textarea plus a long hint). Build it
  // when the disclosure is opened instead of for every row of a long book.
  const pron = row.querySelector('.book-seg-pron');
  let pronBuilt = false;
  const buildPron = () => {
    if (pronBuilt) return;
    pronBuilt = true;
    pron.insertAdjacentHTML('beforeend', `
      <textarea class="book-seg-pron-text" rows="2" data-i18n-ph="audiobooks.segment.pronounce_ph"></textarea>
      <div class="hint" data-i18n="audiobooks.segment.pronounce_hint"></div>
      <label class="switch">
        <input class="book-seg-pron-ignore" type="checkbox" />
        <span data-i18n="audiobooks.segment.ignore_global"></span>
      </label>`);
    const text = pron.querySelector('.book-seg-pron-text');
    text.value = formatPronunciations(segment.pronunciations);
    pron.querySelector('.book-seg-pron-ignore').checked = !!segment.ignore_global_pronounce;
    text.addEventListener('input', markStale);
    pron.querySelector('.book-seg-pron-ignore').addEventListener('change', markStale);
    applyI18n(pron);
  };
  pron.addEventListener('toggle', () => { if (pron.open) buildPron(); });
  if (pron.open) buildPron();

  // A row's position can change without a rebuild (delete removes just its
  // own row), so handlers resolve the index at click time.
  const currentIndex = () => [...row.parentElement.querySelectorAll('.book-seg')].indexOf(row);
  row.querySelector('.seg-preview').onclick = (e) =>
    previewSegment(chapterIndex, currentIndex(), e.currentTarget);
  row.querySelector('.seg-play').onclick = () => playBookSegment(segment.id);
  row.querySelector('.seg-rerun').onclick = () => synthesizeBook([segment.id]);
  row.querySelector('.seg-up').onclick = () => {
    const i = currentIndex();
    const list = row.parentElement;
    collectBookEditor();
    const segments = bookDraft.chapters[chapterIndex].segments;
    [segments[i - 1], segments[i]] = [segments[i], segments[i - 1]];
    list.insertBefore(row, list.querySelectorAll('.book-seg')[i - 1]);
    renumberBookRows(list);
  };
  row.querySelector('.seg-down').onclick = () => {
    const i = currentIndex();
    const list = row.parentElement;
    collectBookEditor();
    const segments = bookDraft.chapters[chapterIndex].segments;
    [segments[i + 1], segments[i]] = [segments[i], segments[i + 1]];
    list.insertBefore(list.querySelectorAll('.book-seg')[i + 1], row);
    renumberBookRows(list);
  };
  row.querySelector('.seg-copy').onclick = () => {
    const i = currentIndex();
    const list = row.parentElement;
    collectBookEditor();
    const segments = bookDraft.chapters[chapterIndex].segments;
    const copy = cloneBook(segments[i]);
    copy.id = bookNewId('s');
    copy.tts_path = '';
    copy.tts_duration = 0;
    copy.status = 'pending';
    segments.splice(i + 1, 0, copy);
    const newRow = bookSegmentRow(copy, chapterIndex, i + 1);
    list.insertBefore(newRow, row.nextSibling);
    renumberBookRows(list);
    syncBookMeta();
  };
  row.querySelector('.seg-del').onclick = () => {
    const i = currentIndex();
    const list = row.parentElement;
    // Removing the focused delete button makes WebKit scroll the page to
    // the top; drop focus first. Rebuilding the whole book for one deletion
    // also flashes every chapter, so remove just this row.
    const active = document.activeElement;
    if (active && active !== document.body) active.blur();
    const scrollY = window.scrollY;
    collectBookEditor();
    bookDraft.chapters[chapterIndex].segments.splice(i, 1);
    row.remove();
    renumberBookRows(list);
    syncBookMeta();
    if (scrollY > 0 && window.scrollY !== scrollY) window.scrollTo(0, scrollY);
  };
  return row;
}

// Refresh row numbers and the move buttons after a row was removed in place.
function renumberBookRows(list) {
  const rows = [...list.querySelectorAll('.book-seg')];
  rows.forEach((row, index) => {
    row.querySelector('.seg-index').textContent = String(index + 1);
    row.querySelector('.seg-up').disabled = index === 0;
    row.querySelector('.seg-down').disabled = index === rows.length - 1;
  });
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
  bookDraft.pronunciations = parsePronunciations($('bookPronText').value);

  const previous = new Map();
  const previousChapters = new Map();
  for (const chapter of bookDraft.chapters) {
    previousChapters.set(chapter.id, chapter);
    for (const segment of chapter.segments) previous.set(segment.id, segment);
  }
  bookDraft.chapters = [...document.querySelectorAll('#bookChapters .book-chapter')].map((el) => {
    const oldChapter = previousChapters.get(el.dataset.id);
    const list = el.querySelector('.book-seg-list');
    // A chapter whose rows were never built (still far from the viewport)
    // has nothing to read back; its draft copy is already current because
    // only visible rows can be edited.
    if (list && !list.dataset.rendered) {
      return {
        id: el.dataset.id,
        title: el.querySelector('.book-chapter-title').value,
        segments: oldChapter ? oldChapter.segments : [],
      };
    }
    const segments = [...el.querySelectorAll('.book-seg')].map((row) => {
      const old = previous.get(row.dataset.id) || {};
      // A closed pronunciation disclosure has no editor yet; its values are
      // still whatever the draft holds.
      const pronText = row.querySelector('.book-seg-pron-text');
      const pronIgnore = row.querySelector('.book-seg-pron-ignore');
      return {
        ...old,
        id: row.dataset.id,
        text: row.querySelector('.book-seg-text').value,
        voice_id: row.querySelector('.book-seg-voice').value,
        trim: row.querySelector('.book-seg-trim').checked,
        gain_db: Number(row.querySelector('.book-seg-gain').value) || 0,
        pronunciations: pronText
          ? parsePronunciations(pronText.value)
          : old.pronunciations || [],
        ignore_global_pronounce: pronIgnore
          ? pronIgnore.checked
          : !!old.ignore_global_pronounce,
      };
    });
    return {
      id: el.dataset.id,
      title: el.querySelector('.book-chapter-title').value,
      segments,
    };
  });
}

function mutateBook(fn) {
  collectBookEditor();
  // WebKit scrolls the page to the top when the element that has focus is
  // removed by the rebuild — and the focused element is the delete/move
  // button the user just clicked. Drop focus first, then put the viewport
  // back where it was in case the engine moved it anyway.
  const active = document.activeElement;
  if (active && active !== document.body) active.blur();
  const scrollY = window.scrollY;
  fn(bookDraft);
  renderBookChapters();
  if (scrollY > 0 && window.scrollY !== scrollY) window.scrollTo(0, scrollY);
}

function bookBody() {
  return {
    name: bookDraft.name,
    engine_id: bookDraft.engine_id,
    voice_id: bookDraft.voice_id,
    params: bookDraft.params,
    pronunciations: bookDraft.pronunciations || [],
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
        pronunciations: segment.pronunciations || [],
        ignore_global_pronounce: !!segment.ignore_global_pronounce,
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
  syncBookPronunciation();
  // The rows already show what was saved; only the header totals and the
  // Generate button depend on counts. Re-rendering every row here made
  // "Generate all" pause for seconds before the job even started.
  syncBookMeta();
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
  syncBookPronunciation();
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
  stopBookPlayback();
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
          pronunciations: segment.pronunciations || [],
          book_pronunciations: bookDraft.pronunciations || [],
          ignore_global_pronounce: !!segment.ignore_global_pronounce,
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

async function synthesizeBook(only = [], { force = false } = {}) {
  if (!currentBook) return;
  if (bookSynthJobId) {
    const name =
      bookSynthBookId === currentBook.id ? currentBook.name : bookSynthOtherName();
    toast(t('audiobooks.synth.other_running', { name }), true);
    return;
  }
  if (force) {
    const { total } = bookSynthCounts(bookDraft || currentBook);
    const yes = await confirmAction(
      t('audiobooks.synth.regenerate_confirm', { n: total }),
      {
        title: t('audiobooks.synth.regenerate_all'),
        okText: t('audiobooks.synth.regenerate_all'),
      },
    );
    if (!yes) return;
  }
  try {
    await saveBook(true);
  } catch (e) {
    toast(t('audiobooks.save_failed') + e.message, true);
    return;
  }
  const jobBookId = currentBook.id;
  const fd = new FormData();
  for (const id of only) fd.append('segment', id);
  if (force) fd.append('force', '1');
  const progress = $('bookSynthProgress');
  const status = $('bookSynthStatus');
  const showingJob = () => !!currentBook && currentBook.id === jobBookId;
  progress.hidden = false;
  progress.value = 0;
  status.textContent = t('audiobooks.synth.starting');
  $('bookSynthesize').disabled = true;
  try {
    const result = await runJob(
      `/api/audiobooks/${encodeURIComponent(jobBookId)}/synthesize`,
      fd,
      {
        started: ({ id }) => {
          bookSynthJobId = id;
          bookSynthBookId = jobBookId;
          $('bookSynthCancel').hidden = false;
          syncBookSynthButton();
        },
        stage: (e) => {
          if (showingJob()) status.textContent = e.message;
        },
        progress: (e) => {
          if (showingJob()) progress.value = e.value;
        },
        segment: (e) => {
          if (showingJob()) applyBookSegmentDone(e.id, e.duration, e.path);
        },
      },
    );
    if (showingJob()) {
      status.textContent = result.cancelled
        ? t('audiobooks.synth.cancelled')
        : t('audiobooks.synth.done');
    }
    // Only refresh the editor when it still shows the book that generated;
    // another book's unsaved edits must survive the job finishing.
    if (showingJob()) await reloadCurrentBook();
    await loadAudiobooks();
  } catch (e) {
    if (showingJob()) status.textContent = t('audiobooks.synth.failed') + e.message;
    // Pick up the segments saved before the failure so the resume count and
    // the per-segment statuses reflect what is really left.
    if (showingJob()) await reloadCurrentBook().catch(() => {});
  } finally {
    bookSynthJobId = null;
    bookSynthBookId = null;
    $('bookSynthCancel').hidden = true;
    if (!showingJob()) {
      // The user moved on to another book; this job's progress and status do
      // not belong there.
      status.textContent = '';
      progress.hidden = true;
    }
    syncBookSynthButton();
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

function exportFileName(format) {
  if (format === 'wav') return 'book.wav';
  if (format === 'mp3-split') return 'book-chapters.zip';
  if (format === 'm4b') return 'book.m4b';
  return 'book.mp3';
}

function downloadBookExport(book, name) {
  const stem = (book.name || 'audiobook').replace(/[\\/:*?"<>|]+/g, '_');
  const link = document.createElement('a');
  link.href = `/api/audiobooks/${encodeURIComponent(book.id)}/files/${encodeURIComponent(name)}?v=${book.updated_at}`;
  link.download = exportDownloadName(stem, { name, kind: name.split('.').pop() });
  document.body.appendChild(link);
  link.click();
  link.remove();
}

// The desktop shell exposes a handful of commands to the SPA (the page is
// served by the local HTTP server, so it is a "remote" origin to Tauri). A
// plain browser has no __TAURI_INTERNALS__ and keeps the download behaviour.
function tauriInvoke(command, args) {
  const internals = window.__TAURI_INTERNALS__;
  if (!internals || typeof internals.invoke !== 'function') {
    return Promise.reject(new Error('not running in the desktop app'));
  }
  return internals.invoke(command, args);
}

function isDesktopApp() {
  return window.isTauri === true && !!window.__TAURI_INTERNALS__;
}

// Exports either the open draft (saving it first) or a book straight from the
// library card. The finished file is downloaded and also listed in the editor.
async function exportBook(book = currentBook) {
  if (!book) return;
  const editing = !!(currentBook && bookDraft && currentBook.id === book.id);
  try {
    if (editing) await saveBook(true);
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
  const fileName = exportFileName(format);
  // In the desktop app, choose the destination before any encoding work:
  // the native save panel then appears right away instead of after a long
  // wait. Browsers keep the normal download at the end.
  let prePicked = false;
  let savePath = null;
  if (isDesktopApp()) {
    const stem = (book.name || 'audiobook').replace(/[\\/:*?"<>|]+/g, '_');
    const suggested = exportDownloadName(stem, { name: fileName, kind: fileName.split('.').pop() });
    try {
      savePath = await tauriInvoke('pick_export_path', { suggestedName: suggested });
      if (!savePath) return; // cancelled at the save panel
      prePicked = true;
    } catch (e) {
      // Command unavailable: fall back to downloading when the job finishes.
      prePicked = false;
    }
  }
  const fd = new FormData();
  fd.append('format', format);
  fd.append('bitrate', dialog.values.bitrate || '128');
  const progress = $('bookSynthProgress');
  const status = $('bookSynthStatus');
  const button = $('bookExport');
  // A library card has no status line, so its Export button shows progress.
  const cardButton = editing
    ? null
    : (bookCardEl(book.id)?.querySelector('.book-export') || null);
  const showCardProgress = (value) => {
    if (!cardButton) return;
    cardButton.textContent = `${t('audiobooks.export.running')} ${Math.round(value * 100)}%`;
  };
  progress.hidden = false;
  progress.value = 0;
  status.textContent = t('audiobooks.export.starting');
  button.disabled = true;
  if (cardButton) {
    cardButton.disabled = true;
    showCardProgress(0);
  }
  try {
    const result = await runJob(
      `/api/audiobooks/${encodeURIComponent(book.id)}/export`,
      fd,
      {
        stage: (e) => { status.textContent = e.message; },
        progress: (e) => {
          progress.value = e.value;
          showCardProgress(e.value);
        },
      },
    );
    status.textContent = result.cancelled
      ? t('audiobooks.synth.cancelled')
      : t('audiobooks.export.done');
    if (editing) await reloadCurrentBook();
    await loadAudiobooks();
    if (!result.cancelled) {
      const fresh = editing
        ? currentBook
        : await api(`/api/audiobooks/${encodeURIComponent(book.id)}`);
      if (prePicked && savePath && fresh) {
        const url = new URL(
          `/api/audiobooks/${encodeURIComponent(fresh.id)}/files/${encodeURIComponent(fileName)}?v=${fresh.updated_at}`,
          location.href,
        ).href;
        try {
          const saved = await tauriInvoke('save_export', { url });
          toast(t('audiobooks.export.saved', { path: saved }));
        } catch (e) {
          toast(t('audiobooks.export.save_failed') + e.message, true);
        }
      } else if (fresh) {
        downloadBookExport(fresh, fileName);
        toast(t('audiobooks.export.done'));
      }
    }
  } catch (e) {
    status.textContent = t('audiobooks.export.failed') + e.message;
    toast(t('audiobooks.export.failed') + e.message, true);
  } finally {
    // A cancelled or failed job leaves the pre-chosen path unused; drop it
    // so a later unrelated download cannot silently overwrite that file.
    if (prePicked) tauriInvoke('clear_export_path').catch(() => {});
    button.disabled = false;
    if (cardButton) {
      cardButton.disabled = false;
      cardButton.textContent = t('audiobooks.export');
    }
  }
}

function playBookSegment(segmentId) {
  if (!currentBook || !segmentId) return;
  stopBookPlayback();
  const player = $('bookSegAudio');
  if (player.dataset.segment === segmentId && !player.paused) {
    player.pause();
    return;
  }
  player.dataset.segment = segmentId;
  // A regenerated segment reuses the same URL, so bypass the browser cache
  // and always fetch the bytes currently on disk.
  player.src = `/api/audiobooks/${encodeURIComponent(currentBook.id)}/segments/${encodeURIComponent(segmentId)}/audio?t=${Date.now()}`;
  pauseOtherAudio(player);
  player.play().catch(() => toast(t('ui.failed'), true));
}

async function deleteBook(book) {
  if (!(await confirmAction(t('audiobooks.delete_confirm').replace('{name}', book.name)))) return;
  try {
    if (bookPlayer && bookPlayer.book.id === book.id) stopBookPlayback();
    await api(`/api/audiobooks/${encodeURIComponent(book.id)}`, { method: 'DELETE' });
    toast(t('audiobooks.deleted'));
    if (currentBook && currentBook.id === book.id) closeBookEditor();
    await loadAudiobooks();
  } catch (e) {
    toast(t('ui.failed') + e.message, true);
  }
}

// New audiobooks are created empty and opened straight in the editor; the
// library is the only entry point.
async function createBook() {
  const button = $('newBookBtn');
  button.disabled = true;
  try {
    const book = await api('/api/audiobooks', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: t('audiobooks.default_name'),
        engine_id: '',
        voice_id: '',
      }),
    });
    await loadAudiobooks();
    openBook(book);
  } catch (e) {
    toast(t('ui.failed') + e.message, true);
  } finally {
    button.disabled = false;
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

function bookFileTitle(file) {
  return file.name
    .replace(/\.[^.]+$/, '')
    .replace(/[_\-\s]*(全文|全本|完本|精校版)$/, '')
    .trim();
}

async function parseBookFile(file, skipFrontMatter) {
  const title = bookFileTitle(file);
  let parsed;
  if (/\.pdf$/i.test(file.name)) {
    // PDF text extraction runs on the server: poppler when installed,
    // otherwise the built-in Rust extractor.
    const fd = new FormData();
    fd.append('file', file);
    if (skipFrontMatter) fd.append('skip_front_matter', '1');
    parsed = await api('/api/audiobooks/import', { method: 'POST', body: fd });
  } else if (/\.txt$/i.test(file.name)) {
    const text = await readTextFile(file);
    if (!text.trim()) throw new Error(t('audiobooks.import.empty_file'));
    parsed = await api('/api/audiobooks/parse', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text, title, skip_front_matter: !!skipFrontMatter }),
    });
  } else {
    throw new Error(t('audiobooks.import.unsupported'));
  }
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

async function pickBookFile() {
  const res = await showDialog({
    title: t('audiobooks.import.title'),
    message: t('audiobooks.import.hint'),
    okText: t('audiobooks.import.run'),
    fields: [
      { type: 'file', name: 'file', accept: '.txt,.pdf,text/plain,application/pdf', label: t('audiobooks.import.file') },
      {
        type: 'checkbox',
        name: 'skip_front_matter',
        label: t('audiobooks.import.skip_front'),
        value: true,
      },
    ],
  });
  if (!res || !res.ok) return null;
  if (!res.values.file) {
    toast(t('audiobooks.import.need_file'), true);
    return null;
  }
  return res.values;
}

async function importNewBook() {
  const picked = await pickBookFile();
  if (!picked) return;
  const button = $('importBookBtn');
  button.disabled = true;
  try {
    const parsed = await parseBookFile(picked.file, picked.skip_front_matter);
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

$('newBookBtn').onclick = createBook;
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
  // Every cached segment was spoken by the old engine.
  invalidateBookAudio({ all: true });
  renderBookChapters();
};
// The default voice only affects segments that inherit it (empty voice_id);
// the effect preset is applied to every segment.
$('bookVoice').onchange = () => {
  if (!bookDraft) return;
  collectBookEditor();
  invalidateBookAudio();
  renderBookChapters();
};
$('bookPreset').onchange = () => {
  if (!bookDraft) return;
  collectBookEditor();
  invalidateBookAudio({ all: true });
  renderBookChapters();
};
// Engine parameters change the audio for the whole book. Sliders fire `input`
// while dragging, so only update the button then; on `change` (release/select)
// also rebuild the status pills.
function markBookParamsStale(collect) {
  if (!bookDraft) return;
  if (collect) collectBookEditor();
  invalidateBookAudio({ all: true });
  if (collect) renderBookChapters();
  else syncBookSynthButton();
}
$('bookEngineParams').addEventListener('input', () => markBookParamsStale(false));
$('bookEngineParams').addEventListener('change', () => markBookParamsStale(true));
$('bookPronText').addEventListener('input', () => {
  const list = parsePronunciations($('bookPronText').value);
  $('bookPronCount').textContent = list.length ? `(${list.length})` : '';
  invalidateBookPronunciations();
});
$('bookSave').onclick = () => {
  saveBook().catch((e) => toast(t('audiobooks.save_failed') + e.message, true));
};
$('importBookBtn').onclick = importNewBook;
$('bookSynthesize').onclick = () =>
  synthesizeBook([], { force: $('bookSynthesize').dataset.force === '1' });
$('bookSynthCancel').onclick = cancelBookSynth;
$('bookExport').onclick = () => exportBook();
$('bookClose').onclick = () => {
  closeBookEditor();
  loadAudiobooks();
};
$('bookAddChapter').onclick = () => mutateBook(() => {
  bookDraft.chapters.push(newBookChapter());
});
