# Voices

English | [中文](voices.zh-CN.md) · [← User manual](index.md)

**Voice library** stores named reference clips. A saved voice works with any
cloning engine: choose it on Synthesize, Convert, Subtitles or Audiobooks and
the engine speaks in that timbre. A voice can be one recording or several
takes joined together.

## Creating a voice

Press **New voice** and provide:

- **Voice name** — how it appears in every picker.
- **Reference clip** — record or upload 3–10 seconds of clean, single-speaker
  speech. Browser recordings become 24 kHz mono WAV.
- **Reference transcript** — exactly what the clip says. ZipVoice requires
  it; other engines may use it to improve alignment.

Save, and the voice appears in the library immediately. To build a voice
from several takes, select them in [Recording library](captures.md) and press
**New voice from selected** instead.

## Reference length

A voice card can set **Reference length**, the amount of audio handed to the
engine:

- Range is 1–15 s, and never above the selected engine's own limit.
- Setting it trims the clip and re-transcribes the trimmed audio, so the
  stored transcript still matches.
- **Use the full reference clip** clears the setting and returns to the
  original clip and transcript.
- Changing a voice's takes or replacing its clip clears the setting, because
  the trimmed transcript no longer matches.

Shorter references make the first synthesis faster. 3–10 s is usually
enough; beyond the engine's limit the extra audio is cut anyway.

## Previewing and editing

- **Preview** plays the reference the engine receives.
- **Edit** changes the name, transcript, clip or reference length.
- A voice built from takes shows a take count; the library page shows how
  much of it the current engine will use.
- Deleting a voice leaves its takes in the library.

## Preset voices

Some engines ship built-in speakers (for example Kokoro, Qwen3-TTS and
Ming-3.0). They appear directly in the engine's voice picker and do not need
a saved voice or reference clip. They cannot be edited or exported; use a
saved voice when you need a custom timbre.

## Export and import

- **Export** a single voice as a portable `.lvvoice.zip` (manifest + WAV).
- **Export batch** writes the selected voices to one `.lvvoices.zip`.
- **Import voice** accepts a single archive or a batch archive. When names
  already exist, choose a strategy:
  - **Skip existing** (default) — leave local voices untouched.
  - **Create copies** — import every voice, suffixing name clashes.
  - **Overwrite matching** — replace local voices with the archive version.

The import report shows how many were imported, skipped and overwritten.

## Tips

- **A consistent reference clones best.** One speaker, one microphone, one
  room; avoid music and reverb.
- **Match the transcript to the clip.** A wrong transcript can hurt engines
  that align on it.
- **Try a shorter reference first.** If a clone sounds unstable, set the
  reference length to the cleanest 5–8 s.
- **Name voices by use.** “News anchor”, “Narrator — warm”, “Character —
  child” is easier to scan than “voice1”.
- **Share voices with the archive format.** `.lvvoice.zip` carries the audio
  and metadata, so another machine can import it without the original takes.

## Limits

- Reference audio is capped at 60 s for export; engines use only their own
  limit (usually 10–15 s).
- A reference can be built from any number of takes, but takes beyond the
  engine limit are not used for conditioning.
- A manual transcript edit or a take change can clear timed cues and the
  reference length, because they no longer match the audio.
- Preset voices are not part of the voice library and cannot be exported.

## Related

- [Recording library](captures.md) — record, clean and transcribe takes.
- [Synthesize](synthesize.md) — use a voice for a single clip.
- [Convert](convert.md) — use a voice as the conversion target.
- [HTTP API](../api.md#voices) — `/api/profiles*` endpoints.
