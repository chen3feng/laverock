# Audiobooks

English | [中文](audiobooks.zh-CN.md) · [← User manual](index.md)

**Audiobooks** (e-book narration) turns a long text into a narrated book.
Import a TXT or text-based PDF (or build one by hand), organize it into
chapters and segments, choose a voice per segment, generate the whole book,
and export it as WAV, MP3, chaptered MP3 or M4B. This is the page for novels
and long-form reading; for a short clip use [Synthesize](synthesize.md).

## Creating a book

### Import a book

Press **Import book** and choose a local `.txt` or `.pdf` file. The importer:

- Starts a new chapter at recognizable headings such as `第一章`, `Chapter
  12`, `序章`, `Prologue`, `PART I` or `1 HOW TO BUILD A UNIVERSE`.
- Treats blank lines as paragraph breaks.
- Rejoins hard-wrapped lines and words split by a hyphen at the line end.
- Drops page numbers, running headers/footers that repeat across pages, and
  footnotes, including paragraphs set in a smaller font at the page bottom.
- Keeps superscripts (`10^-43`, `km^3`) and removes the footnote reference
  marks (`*`, small numbers) attached to the body text.
- Cuts very long paragraphs at sentence boundaries into manageable segments.

PDF import handles text-based PDFs only; a scanned book needs OCR first.
When poppler's `pdftotext` is installed it is used for extraction; its word
positions and font sizes give the best layout, superscript and footnote
handling. Two-column pages are read down the left column and then the right,
and running headers, footers and page numbers are dropped. Otherwise a
built-in Rust extractor runs, so no extra tools are
required, but footnotes and complex layouts are handled less reliably. **Skip table of contents and title page** drops a
printed TOC and title page so narration starts with the first real chapter.
Text files up to 32 MB and PDFs up to 64 MB are accepted. EPUB is not
supported yet.

### Start from scratch

**New audiobook** creates an empty book with one chapter. Add chapters and
segments in the editor, or paste text into segments directly.

## Editing the book

The editor has book-level settings and a chapter/segment tree.

### Book settings

- **Synthesis engine** — the engine used for the whole book.
- **Default voice** — a saved voice, a preset speaker, or the engine default.
  A segment can override it.
- **Post-processing** — a saved effect preset applied to every segment.
- **Engine parameters** — the same manifest controls as the Synthesize page.
- **Paragraph gap** — silence between segments in a chapter (default 350 ms,
  maximum 5000 ms).
- **Chapter gap** — silence between chapters (default 1500 ms, maximum
  10000 ms).

Changing the engine, effect preset or engine parameters invalidates cached
audio, because the result would no longer match.

### Chapters and segments

Each chapter has a title and an ordered list of segments. You can add,
delete and move chapters, and add, duplicate or delete segments.

Above the chapter list is **Book pronunciation overrides**: one
`original => replacement` per line, applied to every segment of this book.
Precedence is segment > book > the global table in Settings, with the more
specific level winning on the same original.

A segment carries:

- **Text** — what is spoken.
- **Voice** — an optional override of the book's default voice.
- **Trim leading/trailing silence** — removes dead air around the segment.
- **Gain (dB)** — a per-segment volume adjustment.
- **Pronunciation overrides** — the same `original => replacement` syntax as
  the Synthesize page, applied only to this segment. **Ignore global and
  book tables** makes this segment use only its own entries.
- **Preview** — synthesizes and plays the segment without saving it.
- **Re-generate this segment only** — after a text or voice change.

Editing a segment's text, voice, trim, gain or overrides marks its cached
audio stale. Changing the engine, its parameters or the effect preset marks
every segment stale; changing the book's default voice marks the segments
that inherit it (those without a voice of their own). Changing the book's
pronunciation overrides only affects the segments that have not opted out;
changing the global pronunciation table marks every segment in every book
pending, because the spoken text may have changed.

## Generating

Press **Generate all**. The job walks the book in order and saves each
finished segment immediately as an MP3 cache, so:

- Switching pages or closing the editor does not lose progress.
- As soon as a segment finishes, its **▶** button plays it — no need to wait
  for the whole book.
- **Cancel** stops between segments and keeps what is done.
- Running again skips finished segments and continues with the rest; the
  button shows **Generate remaining (n)**.

When every segment is done, the same button becomes **Regenerate all**. Use
it after the engine model itself changed, or to re-roll the whole book. It
asks for confirmation first; old audio stays playable and exportable while
the new audio replaces each segment, and each replaced segment can be
auditioned immediately. Cancelling midway leaves the remaining segments
resumable with **Generate remaining (n)**.

Progress and the current segment are shown above the tree. A segment that
fails is marked failed; fix its settings and re-run it alone.

When every segment is done, close the editor and use the book card in the
library to **Play** the whole book. Playback offers chapter navigation,
±15 s seeking and a speed control.

## Exporting

Press **Export…** and choose:

| Format | Result |
| --- | --- |
| WAV | One uncompressed file for the whole book |
| MP3 | One MP3 with chapter marks in an ID3 tag |
| MP3 split | A ZIP with one MP3 per chapter, numbered and named |
| M4B | A chaptered audiobook file; requires `ffmpeg` |

**Bitrate** applies to MP3 and M4B, from 16 to 128 kbps. The segment cache is
128 kbps, so a higher export bitrate adds no information. M4B is unavailable
without `ffmpeg`; WAV and MP3 export do not need it. Finished exports are
kept with the book and downloadable from its card.

## Tips

- **Clean the source text first.** Fix chapter headings and remove page
  numbers before importing; the parser is deliberately simple.
- **Use per-segment voices sparingly.** One narrator is easier to follow;
  change voices for dialogue or letters only when it helps.
- **Preview a few segments before generating the book.** A wrong
  pronunciation or voice is cheaper to fix on one segment than on 300.
- **Use the global pronunciation table for names that recur.** Put a whole
  word or phrase there, not a single heteronym; override context-dependent
  readings per segment.
- **Generate in one sitting where possible.** Resuming works, but each
  engine reload adds startup time.

## Limits

- TXT import accepts up to 32 MB; one segment may hold up to 20,000
  characters, and the importer splits paragraphs at about 1000 characters.
- A chapter title is limited to 200 characters.
- The book has one engine; only the voice, trim, gain and pronunciation can
  vary per segment.
- M4B export needs `ffmpeg`. MP3 chapter marks are metadata; some players
  ignore them.
- Generated segment caches are MP3; deleting a book deletes its audio and
  exports.

## Related

- [Synthesize](synthesize.md) — test a voice or pronunciation on one line.
- [Voices](voices.md) — create the narrator voice.
- [Pronunciation](../models.md#pronunciation) — how overrides and pinyin
  work.
- [Models](../models.md) — engine speed and long-text behavior.
- [HTTP API](../api.md#audiobooks) — `/api/audiobooks*` endpoints.
