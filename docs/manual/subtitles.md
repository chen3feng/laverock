# Subtitles

English | [中文](subtitles.zh-CN.md) · [← User manual](index.md)

**Subtitles** (the *Subtitles* page, internally a *project*) pairs one audio
or video source with timed cues. It can transcribe the source, let you fix
the timeline, dub each cue with a chosen engine and voice, mix the dub over
the original, and export subtitles, audio or a finished video.

## Creating a project

Press **New project** and provide:

- **Audio or video file** — WAV directly; MP3, M4A, FLAC, OGG and common
  video formats need `ffmpeg`. The first audio track is extracted as mono
  48 kHz WAV for editing and dubbing; the original upload is kept for the
  player.
- **Or record a clip** — a WAV recorded in the browser.
- **Project name**.
- **Existing subtitles (optional)** — an SRT or VTT file. With subtitles the
  clip is not transcribed; without them, the installed speech-recognition
  model fills the cues.

Video projects also record width, height and frame rate. Uploads are capped
at 1 GB (200 MB for WAV, which is decoded in memory).

## Editing the timeline

Open a project to see the player and the cue list. Each cue has a start
time, an end time, the original text, and an optional translation. The
translation is what the dub speaks when it is non-empty; otherwise the
original text is used.

- **Save cues** stores the whole list.
- **Re-transcribe** replaces the cues with a fresh recognition pass and also
  saves the transcript to [History](history.md).
- **SRT / VTT** download the current cues.
- **Add cue** appends an empty row; **Delete** removes a project and its
  source.

Cue times must be finite, non-negative, with `end > start` and a start
inside the clip. Overlapping cues are allowed. Editing a cue's text or
translation deletes its stale audio and resets it to *pending*.

## Dubbing

Choose a **Synthesis engine** and a **Voice**, then press **Generate dub**.
The job synthesizes one WAV per cue and updates each cue's status. While it
runs you can keep editing; **Cancel** stops the job between cues.

Per cue you can:

- **Play** the generated audio.
- **Re-generate this cue only** after changing its text, translation or
  voice.

An empty voice means the engine's own default, as on the Synthesize page.
A preset-voice engine uses its default speaker; a cloning engine uses the
saved voice you pick.

## Mixing

The mix lays the dubbed cues over the source at their start times:

- **Background** sets the source volume (0–2).
- **Voice** sets the dub volume (0–2).
- **Duck the background under the voice** dips the background to 35 % while
  a cue speaks, with 100 ms ramps.

Press **Mix and export** to render `mix.wav`. The mix runs to the end of the
last cue even when it passes the source, so a long dub is not cut off. The
result is playable and downloadable and is recorded as the project's export.

## Exporting video

For a video project, choose the **Audio track**:

- **Mix (dub)** — the recorded mix; it must exist.
- **Original audio** — the source's own track.

**Include soft subtitles** attaches the cues as selectable subtitles. The
picture is copied without re-encoding; only the audio is encoded (AAC in
MP4/MOV/MKV, Opus in WebM). Soft subtitles use `mov_text`, SRT or WebVTT
depending on the container. The export is cut to the project duration so
picture and sound end together.

Containers that cannot hold soft subtitles return an error unless subtitles
are turned off.

## Tips

- **Import existing subtitles when you have them.** It avoids a transcription
  pass and keeps your approved timing.
- **Write translations only where the dub differs.** Empty translations fall
  back to the original text.
- **Re-run single cues, not the whole project.** After a small fix, use
  *Re-generate this cue only*.
- **Check the mix before exporting video.** The mix is a separate step, so
  you can audition and redo it without re-encoding the picture.
- **Keep ffmpeg configured.** Non-WAV imports, video playback and video
  export all need it; WAV-only projects do not.

## Limits

- WAV uploads are capped at 200 MB and media uploads at 1 GB.
- Cue times must start inside the clip and end after they start; overlaps
  are allowed.
- A project has one source and one cue list; it is not a multi-track editor.
- Video export copies the picture, so it cannot resize or re-time the video.
- Soft subtitles depend on the container; unsupported combinations fail
  unless subtitles are disabled.

## Related

- [Transcribe](transcribe.md) — the recognition workspace behind the initial
  cues.
- [Voices](voices.md) — pick or create the dubbing voice.
- [History](history.md) — transcripts and generated audio from projects.
- [Configuration](../configuration.md#video-and-compressed-audio) — ffmpeg
  discovery and export details.
- [HTTP API](../api.md#subtitle-projects) — `/api/projects*` endpoints.
