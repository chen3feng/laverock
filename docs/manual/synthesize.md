# Synthesize

English | [中文](synthesize.zh-CN.md) · [← User manual](index.md)

**Synthesize** turns text into speech with any installed speech engine. It is
the page to use for a single clip, a quick voice test, or a line you want to
download immediately. Long structured work belongs on [Subtitles](subtitles.md)
or [Audiobooks](audiobooks.md).

## Walkthrough

### 1. Pick an engine

The **Engine** list shows every installed engine whose task is speech
synthesis. The line under it shows the engine's backend, languages and
capabilities:

- **Cloning engines** need a reference clip — a saved voice or a temporary
  recording.
- **Preset-voice engines** offer a built-in speaker list and need no clip.
- **Voice-design engines** create a voice from a description instead of a
  sample.

Engine-specific controls appear below the text box after you choose one.

### 2. Choose a voice

Use **Voice** to pick a saved voice. **Preview** plays the reference clip the
engine will receive. The voice card appears only for cloning engines;
preset-voice and voice-design engines expose their own controls below the
text box.

If the engine clones and you have no saved voice, use **Temporary reference
voice**:

- Record in the browser or upload a WAV. Browser recordings become 24 kHz
  mono WAV.
- Aim for 3–10 seconds of clean, single-speaker speech with no music.
- Fill in **Reference transcript** with exactly what the clip says. It is
  required for ZipVoice, LongCat-AudioDiT and CosyVoice zero-shot; VoxCPM2,
  Qwen3-TTS and dots.tts can work without it.
- Optionally name the clip and press **Save voice** to reuse it later.

A saved voice may be built from several takes; see [Voices](voices.md).

### 3. Enter the text

Type or paste the text into **Text to synthesize**. Long text is split by the
engine or by the shared sentence splitter, so a paragraph does not need manual
chunking. The result is joined with short pauses.

### 4. Fix pronunciation (optional)

Engines differ in how well they handle rare characters and heteronyms. Use
**Pronunciation overrides** when an engine reads a character or name wrongly.
The syntax is one rule per line:

```text
# Rare characters and fixed names
祆教 => 仙教
都城 => dū chéng
都城 => du1 cheng2
```

The right side may be a homophone, a synonym, or toned pinyin (tone marks or
tone numbers). Homophones are by far the most common choice; synonyms are
supported but rarely needed. When picking a homophone, prefer a character with
only one reading — a polyphonic substitute may be read the wrong way again.
You can also annotate inline: `都{dū}城`, `都城{dū chéng}很大`. An annotation
applies to the N characters immediately before the braces, where N is the
number of pinyin syllables.

The global table from **Settings** applies first; an entry here with the same
original wins. Tick **Ignore the global table** to skip it for this run. Only
the text sent to the engine changes — the result card and history keep what
you typed. See [Pronunciation](../models.md#pronunciation) for how pinyin is
turned into an unambiguous homophone and why single heteronyms are risky in
the global table.

### 5. Set engine parameters

Controls below the text come from the engine's manifest. Typical ones are
speed, sampling steps, guidance, seed and language. Ranges are enforced by the
server; invalid values are rejected rather than silently clamped.

### 6. Choose takes

**Takes** generates several variants of the same text in one run. Cloning
engines vary them through seed or sampling; listen to each card and download
the one you like. A streaming request supports a single take only.

### 7. Add post-processing (optional)

**Post-processing** applies a chain of effects to the finished audio. Press
**Edit effects** to build a chain from:

| Effect | What it does |
| --- | --- |
| Trim | Cuts leading and trailing near-silence |
| Fade | Adds a fade-in and fade-out |
| Normalize | Scales the peak to a target level |
| Gain | Fixed volume change |
| Compressor | Evens out loud and quiet parts |
| EQ | Low-shelf, mid-bell and high-shelf tone shaping |
| Reverb | Adds a short room tail |
| Speed | Changes tempo without changing pitch |

Effects run in list order. A chain can be saved as a named preset and reused.
A saved voice may also carry a default preset, shown as *Voice default*; an
explicit chain or preset on this page overrides it. Effects need the complete
audio, so **Play as it generates** is unavailable while a chain is active.

### 8. Generate

Press **Generate**. The page shows progress and renders one result card per
take with WAV and MP3 downloads. Every completed generation is added to
[History](history.md) automatically, where you can search it, re-apply effects,
or export subtitles when the engine produced timed cues.

For long text, enable **Play as it generates**: the first sentence starts
playing while the rest is still being synthesized. This requires a single
take and no post-processing. If the connection drops or the app is closed
mid-run, sending the same request again resumes from the next unfinished
sentence.

## Tips

- **Clone quality starts with the reference.** A quiet room, one speaker, no
  music and a matching transcript matter more than the model size.
- **Test a voice with a short line first.** A line that exposes the model's
  weak sounds is cheaper than a whole paragraph.
- **Use the global table for stable names, local overrides for context.** A
  global rule replaces text literally and cannot see neighbouring words.
- **Seed controls reproducibility.** The same seed and text give the same
  result on engines that expose a seed.
- **Long jobs survive page switches.** You can leave Synthesize and come back
  to the result or to History.

## Limits

- A streaming request (`Play as it generates`) supports one take; music and
  multi-take requests ignore streaming.
- Reference clips are trimmed of leading and trailing silence; internal pauses
  are kept unless the engine handles them itself.
- Uploaded reference audio is capped at 200 MB by the API; a practical
  reference is far smaller.
- History keeps at most 100 entries or 1 GiB.
- Pinyin overrides cover about 800 toned syllables. A syllable without a
  built-in homophone keeps the original character, so write the homophone
  directly in that case.

## Related

- [Voices](voices.md) — build and manage the clips this page uses.
- [Recording library](captures.md) — record, clean up and transcribe takes.
- [Post-processing and presets](../api.md#post-processing) — the same chain
  through the HTTP API.
- [Models](../models.md) — engine capabilities, speed and licenses.
- [Voice quality](../quality.md) — which engine clones and reads best.
