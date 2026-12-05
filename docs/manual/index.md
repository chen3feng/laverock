# User manual

English | [中文](index.zh-CN.md) · [← Documentation](../index.md)

This manual describes the app page by page. Each guide starts with what the
page is for, then walks through the controls and ends with the limits and
gotchas worth knowing before a long job.

## First run

1. Install the app from the
   [releases page](https://github.com/chen3feng/laverock/releases), or run the
   server from source. macOS builds are Apple Silicon only.
2. Open **Models** and install at least one synthesis engine. ZipVoice
   (~160 MB) is the smallest and fastest on CPU; Kokoro (~135 MB) is the
   lightest way to try preset voices. Install a speech-recognition model
   (SenseVoice, ~234 MB) if you want automatic transcription.
3. Go to **Recording library**, record or upload a 3–10 s clip of clean
   speech. A recording is transcribed automatically; an upload can be
   transcribed from the take. Tick it and choose **New voice from selected**
   to save it, or use a preset voice if the engine offers one.
4. Open **Synthesize**, pick the engine and voice, type text, and press
   **Generate**.

Everything runs on the machine. The app stores models, voices, projects and
history in the system application-data directory and supervises its own
local server; after the models are downloaded it works offline.

## Navigation

The sidebar groups pages by what they do:

| Group | Pages |
| --- | --- |
| **Create** | [Synthesize](synthesize.md), [Music](music.md), [Transcribe](transcribe.md), [Convert](convert.md) |
| **Library** | [Recording library](captures.md), [Voices](voices.md), [Models](../models.md) |
| **Apps** | [Audio tools](tools.md), [Subtitles](subtitles.md), [Audiobooks](audiobooks.md) |
| **System** | [History](history.md), [Settings](settings.md) |

The layout is the same on a phone joined through the [phone remote](../remote.md);
only the desktop shell can change network, model and download settings.

## Engines, tasks and models

An **engine** is one installed model plus the code that runs it. The
**Models** page installs, updates and removes engines and shows the task each
one performs:

| Task | Used by |
| --- | --- |
| Speech synthesis (`tts`) | Synthesize, Subtitles, Audiobooks |
| Voice cloning | Synthesize and the other speech pages, using a saved or temporary reference clip |
| Voice design / preset voices | Synthesize, without a reference clip |
| Music | Music |
| Speech recognition (`asr`) | Transcribe, recording library, subtitle projects |
| Voice conversion (`vc`) | Convert |
| Audio processing (`process`) | Audio tools and voice cleanup |

A model can expose several capabilities at once (for example cloning and
preset voices). The picker on each page only lists engines whose task fits
that page. See [Models](../models.md) for sizes, licenses and per-engine
notes.

## Voices and takes

- A **take** is one recording or upload in the **Recording library**. It
  keeps its audio, transcript and quality warnings.
- A **voice** is one or more takes joined into a reference clip, saved with a
  name in **Voices**. Any cloning engine can then speak new text in it.
- Cloning engines only condition on a limited amount of audio (usually
  10–15 s). A voice can set its own **reference length** to hand over a
  shorter, cleaner cut.
- Preset voices are built into some engines and need no clip.

## Long jobs

Generation, transcription, mixing and export run as **background jobs**. The
page shows progress and keeps working if you switch pages; a cancelled or
failed run can often be resumed:

- Long-text synthesis caches finished sentences under `data/synth-cache/`
  and continues from the next one when you send the same request again.
- Audiobooks save every finished segment, so **Generate remaining** picks up
  where the last run stopped.
- Subtitle dubbing can re-run only the cues you select.

## Files and limits

- Generated WAVs are mono 16-bit PCM at the engine's native sample rate;
  MP3 export uses a built-in encoder, so no system tools are needed.
- Recordings made in the browser become 24 kHz mono WAV.
- **History** keeps at most 100 entries or 1 GiB, whichever comes first.
- Uploads that need decoding in memory are capped at 200 MB; video and
  compressed-audio imports in subtitle projects are capped at 1 GB and need
  `ffmpeg`.
- Audio tools accept WAV only, up to 30 minutes and 200 MB.

## When something is missing

- **No engine in a picker** — install a model for that task on **Models**.
- **No transcription** — install an `asr` model; SenseVoice is the smallest.
- **No voice cleanup or separation** — install the **Voice cleanup** model
  (~165 MB) from **Models**.
- **Cannot import MP3 or video** — install `ffmpeg` and point **Settings →
  ffmpeg path** at it, or put it on `PATH`.
- **M4B export unavailable** — it needs `ffmpeg`; WAV and MP3 exports do not.

## Guides

- [Synthesize](synthesize.md)
- [Music](music.md)
- [Transcribe](transcribe.md)
- [Convert](convert.md)
- [Recording library](captures.md)
- [Voices](voices.md)
- [Subtitles](subtitles.md)
- [Audiobooks](audiobooks.md)
- [Audio tools](tools.md)
- [History](history.md)
- [Settings](settings.md)
