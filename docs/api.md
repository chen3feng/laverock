# HTTP API

English | [中文](api.zh-CN.md) · [← Documentation](index.md)

The server exposes a REST API for everything the UI does, plus an
OpenAI-compatible endpoint so existing TTS clients work unchanged. The base
URL is `http://127.0.0.1:8787` (see [Configuration](configuration.md) to
change host or port).

Requests from the loopback address are trusted and need no credentials. The
LAN listener used by the [phone remote](remote.md) requires a device token
(`Authorization: Bearer …` or the `laverock_device` cookie); everything below
describes the loopback listener.

## Endpoint index

| Method | Path | Description |
| --- | --- | --- |
| GET | `/api/health` | service status, including whether `ffmpeg` was found |
| GET | `/api/engines` | registered engines, defaults and live state |
| POST | `/api/engines/:id/synthesize` | speech, music or sound-effect synthesis |
| POST | `/api/engines/:id/convert` | voice conversion |
| POST | `/api/engines/:id/unload` · `/api/engines/unload` | release one or every loaded model |
| GET | `/api/update` | whether a newer release exists |
| GET | `/api/jobs/:id` · `/events` · `/files/:name` | background job status, events and artifacts |
| POST | `/api/jobs/:id/cancel` | ask a worker to stop |
| GET/POST | `/api/profiles` | saved voices |
| POST/PUT/DELETE | `/api/profiles/:id` | edit or delete a saved voice |
| POST | `/api/profiles/:id/captures` | replace the takes behind a voice |
| GET | `/api/profiles/:id/audio` | the reference clip an engine would receive |
| GET | `/api/profiles/:id/export` · POST `/api/profiles/export` · `/api/profiles/import` | voice archives |
| GET/POST | `/api/captures` | recording library |
| POST/DELETE | `/api/captures/:id` | edit or delete a take |
| GET | `/api/captures/:id/audio` | take audio (original or processed) |
| POST | `/api/captures/:id/enhance` · `/api/captures/:id/transcribe` | cleanup or re-transcribe a take |
| GET | `/api/captures/:id/subtitles` | a take's timed cues |
| POST | `/api/captures/dedupe` | remove byte-identical takes |
| GET/DELETE | `/api/history` · `/api/history/:id` | generation and transcript history |
| GET | `/api/history/:id/audio` · `/input` · `/text` · `/segments` · `/subtitles` | one history entry's media and text |
| POST/DELETE | `/api/history/:id/effects` | apply or revert post-processing |
| GET | `/api/effects` · `/api/effects/presets` | effect catalog and saved presets |
| GET/POST | `/api/effects/presets` · PUT/DELETE `/api/effects/presets/:id` | manage presets |
| POST | `/api/effects/preview` | render an uploaded clip through a chain |
| GET | `/api/tools` · POST `/api/tools/enhance` | denoise and stem separation |
| POST | `/api/audio/mp3` | WAV → MP3 |
| POST | `/api/transcribe` · `/details` · `/stream` · `/subtitles` | speech recognition |
| GET/POST | `/api/projects` | subtitle projects |
| GET/PATCH/DELETE | `/api/projects/:id` | one subtitle project |
| GET | `/api/projects/:id/source` · `/media` | the project's audio track or original media |
| POST | `/api/projects/:id/transcribe` · `/synthesize` · `/mix` · `/export` | project jobs |
| GET | `/api/projects/:id/segments/:segment/audio` | one dubbed cue |
| GET | `/api/projects/:id/files/:name` · `/subtitles` | exports and subtitle downloads |
| GET/POST | `/api/audiobooks` | audiobook library |
| POST | `/api/audiobooks/parse` | split plain text into chapters and segments |
| POST | `/api/audiobooks/import` | extract text from a text-based PDF and split it into chapters |
| GET/PATCH/DELETE | `/api/audiobooks/:id` | one audiobook |
| POST | `/api/audiobooks/:id/synthesize` · `/preview` · `/export` | audiobook jobs |
| GET | `/api/audiobooks/:id/segments/:segment/audio` · `/files/:name` | segment audio and exports |
| GET | `/api/session` · POST `/api/pair/start` · `/api/pair/claim` | pairing state and codes |
| GET/DELETE | `/api/devices` · `/api/devices/:id` | paired phones |
| GET/POST | `/api/settings/lan` · `/api/settings` | LAN listener and machine settings |
| GET | `/api/models` · POST `/api/models/:id/install` · `/api/models/reload` | model catalog and installs |
| GET | `/api/system` | server memory and resident processes |

## Synthesis

`POST /api/engines/:id/synthesize` is multipart. The engine id is the model
directory id from the [catalog](models.md#catalog).

| Field | Meaning |
| --- | --- |
| `text` | required; the text to speak, or the style caption for music |
| `profile_id` | a saved voice; takes precedence over an uploaded prompt |
| `prompt` + `prompt_text` | an ad-hoc reference WAV and its transcript |
| `audio` | a source song for music editing routes and Stable Audio conditioning |
| `samples` | number of takes, 1–4 |
| `effects` | an inline effect chain as JSON |
| `effect_preset` | a saved preset id; an explicit chain wins |
| `pronounce` | one `original => replacement` per field, repeatable |
| `ignore_global_pronounce` | `1` skips the settings table for this request |
| any manifest parameter | `speed`, `num_steps`, `seed`, `task_route`, … |

The response is a WAV unless `x-laverock-stream: 1` is sent, in which case it
is Server-Sent Events (`stage`, `steps`, `wav`, `error`). Add
`x-laverock-job: 1` to run as a background job and receive
`202 {"job_id": "…"}` immediately.

The request-level pronunciation table is combined with the global table:
global first, then request entries; a request entry with the same original
wins. `pronounce` fields are parsed as `original => replacement`, and
`#`-prefixed lines are ignored. Inline annotations (`都{dū}城`) are also
accepted in `text`. Only the engine sees the replacement; history and the
result card keep the original with annotations stripped. See
[Pronunciation](models.md#pronunciation).

### Music

Music engines use the same endpoint. The manifest supplies `task_route` for
ACE-Step (`text2music`, `cover`, `cover-nofsq`, `repaint`, `complete`,
`lego`, `extract`) and `audio_input_kind` for Stable Audio (`none`,
`init_audio`, `inpaint_audio`). Every route except `text2music` requires the
`audio` field. Route-specific controls (`track_name`, `repainting_start`,
`repainting_end`, `repaint_mode`, `repaint_strength`, `audio_cover_strength`,
`cover_noise_strength`, `init_noise_level`, inpaint mask times) are validated
against the same manifest list the UI renders. Music results are stereo and
are recorded in history with their route.

### Streaming

`x-laverock-stream: 1` already turns the response into Server-Sent Events.
Adding `stream_audio=1` makes the server synthesize long text sentence by
sentence and send each piece as it finishes:

```text
event: audio
data: {"i":0,"sr":24000,"ch":1,"wav":"<base64 WAV>"}
```

Every chunk is a complete WAV, so a client can decode and schedule it while
the next sentence is still generating. The server splits text at sentence
boundaries (~100 characters) when the engine has no long-text policy; engines
with one stream their own segments. When the run finishes, the complete audio
still arrives as the final `wav` frame and is recorded once in history.
Streaming applies only to a single take (`samples=1`) and to speech; music
and multi-take requests ignore the field.

Each finished piece is written under `data/synth-cache/` before it is
streamed. If the client disconnects, the job is cancelled, or the process
crashes, sending the same request again (same engine, text, voice and
parameters) reuses the finished pieces and continues from the next one; the
`stage` event reports how many were resumed. A completed run deletes its
pieces.

## Voice conversion

`POST /api/engines/:id/convert` turns an existing recording into a target
voice while keeping its words and timing. It takes multipart `audio` (the
source WAV) plus either `profile_id` or `prompt` (a reference WAV), and any
engine parameters the model declares, and answers with the converted WAV:

```sh
curl -X POST http://127.0.0.1:8787/api/engines/seed-vc/convert \
  -F audio=@source.wav \
  -F profile_id=p1793075127-c66c \
  -F route=v2_vc \
  -o converted.wav
```

Only engines whose task is `vc` or `svc` accept this route; a speech engine
answers `400`. Source audio must be at least 0.5 s and is capped at 200 MB.
With `x-laverock-job: 1` the run becomes a background job whose artifact is
`converted.wav`, so the usual `stage`/`progress`/`audio` events apply.

The parameters of a generic audio.cpp model come from the model's own
`model_spec.json` rather than from app code: `options.request` is rendered in
the UI and validated server-side (unknown names and out-of-range values are
rejected), and the resolved values are passed to audio.cpp as
`--request-option` or the equivalent `request.options` field. This is what
lets a new audio.cpp model be installed with a manifest and a spec alone.

## Transcription

All four `/api/transcribe*` endpoints accept `?model=<id>` to pick an
installed model (SenseVoice, FireRedASR2 CTC/AED, Qwen3-ASR); when omitted,
the most recently installed one is used. `GET /api/models` lists them with
their `engine_id`.

| Endpoint | Response |
| --- | --- |
| `POST /api/transcribe` | `{text}` |
| `POST /api/transcribe/details` | `{text, segments: [{start, end, text}], language, duration}`; saved to history |
| `POST /api/transcribe/stream` | SSE: `segment` per finished cue, then `done` |
| `POST /api/transcribe/subtitles?format=srt\|vtt` | downloadable subtitle file |

Each takes multipart `audio` (WAV). `record=1` also saves the transcript to
history on the plain and streaming endpoints.

Timed transcripts come from the model's token timestamps; the server
aggregates them into sentence-sized cues. Models without token timestamps
fall back to splitting the clip on pauses. `POST /api/captures/:id/transcribe`
stores both the text and the cues in the take, and a manual transcript edit
clears the cues because they would no longer match. Cue times are seconds
from the start of the clip.

## Recording library

A **take** is one recording or upload. `GET /api/captures` returns takes with
their transcript, quality issues and duplicate pointers.

| Endpoint | Meaning |
| --- | --- |
| `POST /api/captures` | multipart `audio` (WAV), optional `name`, `prompt_text`, `enhance` (`denoise`, `vocals`, `both`) → new take |
| `POST /api/captures/:id` | multipart `name` and/or `prompt_text` → edit a take |
| `GET /api/captures/:id/audio` | the take's audio (`?original=1` serves the untouched upload) |
| `POST /api/captures/:id/enhance` | JSON `{mode}` → re-run cleanup from the original, or `off` to revert |
| `GET /api/enhance` | which cleanup stages are installed → `{denoise, vocals}` |
| `POST /api/captures/:id/transcribe` | re-run recognition on the take |
| `GET /api/captures/:id/subtitles?format=srt\|vtt` | the take's timed cues as a file |
| `DELETE /api/captures/:id` | delete a take (it is removed from the voices using it) |
| `POST /api/captures/dedupe` | delete byte-identical takes, repointing voices → `{removed}` |

Cleanup models are optional; `/api/enhance` tells the UI which stages are
available.

## Voices

A voice can be built from one or more takes. `POST /api/profiles` with a
repeated `capture` field creates such a voice; `GET /api/engines` reports
`reference_limit_secs`, the length at which the joined reference is cut,
because each engine only conditions on that much.

| Endpoint | Meaning |
| --- | --- |
| `GET /api/profiles` | saved voices with duration, size and take count |
| `POST /api/profiles` | multipart `name`, `prompt_text`, `prompt` (WAV), or repeated `capture` ids; optional `reference_secs` |
| `POST/PUT /api/profiles/:id` | edit name, transcript, clip or `reference_secs` |
| `POST /api/profiles/:id/captures` | JSON `{captures: [id, …]}` → replace the takes |
| `GET /api/profiles/:id/audio` | reference clip (`?engine=` sets the take limit, `?max_secs=` previews a shorter cut) |
| `DELETE /api/profiles/:id` | delete a voice (its takes stay in the library) |
| `GET /api/profiles/:id/export` | portable `.lvvoice.zip` (manifest + WAV) |
| `POST /api/profiles/export` | JSON `{ids: [...]}` → one `.lvvoices.zip` |
| `POST /api/profiles/import` | multipart `file`: single or batch archive; `strategy=skip` (default), `copy` or `overwrite` |

A voice may carry its own `reference_secs` (1–15 s, and never above the
engine's limit). Setting it trims the clip the engine receives and
re-transcribes the trimmed audio with the installed speech-to-text model, so
the stored transcript still matches; clearing it (`reference_secs=` on
`PUT /api/profiles/:id`) returns to the full clip and the original
transcript. Changing a voice's takes or replacing its clip clears the
setting, because the trimmed transcript no longer matches.

## History

| Endpoint | Meaning |
| --- | --- |
| `GET /api/history` | generated audio and transcripts, newest first (`?task=asr` filters, `?q=` searches text, source name and engine) |
| `GET /api/history/:id/audio` | generated audio (`?format=mp3`, `?variant=original` for the pre-effect file) |
| `GET /api/history/:id/input` | the source clip kept for a voice-conversion entry |
| `GET /api/history/:id/text` | the full result text: transcript or prompt |
| `GET /api/history/:id/segments` | timed transcript cues as JSON |
| `GET /api/history/:id/subtitles?format=srt\|vtt` | timed cues as a file |
| `DELETE /api/history/:id` · `/api/history` | delete one or all entries |
| `POST /api/history/:id/effects` | JSON `{chain, preset?}` → render `processed.wav`; an empty chain reverts |
| `DELETE /api/history/:id/effects` | drop the processed rendering |

History keeps at most 100 entries or 1 GiB. Applying effects keeps the
original `audio.wav`; the processed file is stored beside it and recorded on
the entry.

## Post-processing

`GET /api/effects` returns the effect catalog and saved presets in one call:

```json
{
  "catalog": [
    {"kind": "gain", "label_key": "effects.gain", "params": [{"name": "gain_db", "min": -24, "max": 24, ...}]}
  ],
  "presets": [{"id": "…", "name": "Warm", "chain": {"effects": [...]}}]
}
```

The supported effects are `trim`, `fade`, `normalize`, `gain`, `compressor`,
`eq`, `reverb` and `speed`; a chain may hold at most 16 effects and is applied
in order. Ranges:

| Effect | Parameters |
| --- | --- |
| `trim` | `keep_seconds` 0–2 |
| `fade` | `fade_in`, `fade_out` 0–5 s |
| `normalize` | `peak_db` −24–0 |
| `gain` | `gain_db` −24–24 |
| `compressor` | `threshold_db` −60–0, `ratio` 1–20, `attack_ms` 0.1–100, `release_ms` 10–1000, `makeup_db` 0–24 |
| `eq` | `low_db`, `mid_db`, `high_db` −12–12 |
| `reverb` | `mix` 0–1, `decay_secs` 0.1–5, `pre_delay_ms` 0–100 |
| `speed` | `factor` 0.5–2 |

| Endpoint | Meaning |
| --- | --- |
| `GET /api/effects` | catalog + presets |
| `GET/POST /api/effects/presets` | list or create a named preset |
| `PUT/DELETE /api/effects/presets/:id` | update or delete a preset |
| `POST /api/effects/preview` | multipart `audio` + `chain` JSON → rendered WAV |

Presets are stored in `data/effect-presets.json`; at most 100 are allowed,
names are unique and capped at 80 characters. A voice can reference a preset
as its default chain; an explicit `effects` or `effect_preset` on a synthesis
request overrides it.

## Audio tools

`GET /api/tools` reports `{denoise, separation, mp3}`. `POST
/api/tools/enhance` starts a background job instead of returning audio
directly, because vocal separation runs at roughly twice real time:

- multipart `audio` (WAV) + `mode` (`denoise`, `vocals`, `instrumental`,
  `both`) → `202 {"job_id": "…"}`
- job artifacts: `denoised.wav`, `vocals.wav`, `instrumental.wav`, or — for
  `both` — `vocals.wav`, `instrumental.wav` and `stems.zip`
- uploads must be WAV, at most 200 MB and 30 minutes
- cancelling kills the separator process and removes its temporary directory
- MP3 export reuses `POST /api/audio/mp3`

## Subtitle projects

A **project** pairs one source clip with timed cues.

| Endpoint | Meaning |
| --- | --- |
| `GET/POST /api/projects` | list, or create from multipart `audio` (WAV) or `media`/`video` (any ffmpeg format), optional `name` and `subtitles` (SRT/VTT text) |
| `GET/PATCH/DELETE /api/projects/:id` | read, update (`{name?, source_language?, target_language?, segments?}`) or delete |
| `GET /api/projects/:id/source` | the extracted mono 48 kHz WAV track |
| `GET /api/projects/:id/media` | the original upload for the player |
| `POST /api/projects/:id/transcribe` | recognition over the source; replaces cues and saves the transcript to history |
| `POST /api/projects/:id/synthesize` | dubbing job; repeated `segment` ids re-run only those cues |
| `GET /api/projects/:id/segments/:segment/audio` | one cue's generated audio |
| `POST /api/projects/:id/mix` | mix the dub over the source (`background_volume`, `voice_volume`, `ducking`) |
| `POST /api/projects/:id/export?format=video\|audio` | mux a video or re-run the mix |
| `GET /api/projects/:id/export?format=srt\|vtt` · `/subtitles` | subtitle download |
| `GET /api/projects/:id/files/:name` | a recorded export (`mix.wav`, `export.mp4`) |

`POST /api/projects` accepts an existing SRT/VTT file and imports its cues;
otherwise the project starts empty and transcription fills it. `PATCH`
replaces the whole cue list, so the editor sends every row; cue times must be
finite, non-negative, `end > start`, and start inside the clip (overlaps are
allowed). Each segment also carries `translated`, `tts_path` and `status`;
the last two are server-owned, and editing a cue's text or translation
deletes its stale audio and resets it to `pending`.

The source can be a WAV clip or, when `ffmpeg`/`ffprobe` are available, a
video or compressed audio file (MP4, MOV, MKV, MP3, M4A …). Non-WAV uploads
are streamed to disk rather than held in memory, probed with `ffprobe`, and
their first audio track is extracted as mono 48 kHz WAV. `source.kind` is
`video` or `audio`; video projects also record `width`, `height` and `fps`.
Uploads are limited to 1 GB (200 MB for WAV, which is decoded in memory).
`GET /api/health` reports whether `ffmpeg` was found; Settings accepts an
explicit `ffmpeg_path`, otherwise `LAVEROCK_FFMPEG` is checked and then
`PATH`.

Dubbing uses the project's saved `engine_id` and `voice_id` (set through
`PATCH`; an empty voice means the engine's own default). `POST
/api/projects/:id/synthesize` runs as a background job, speaks `translated`
when it is non-empty and `text` otherwise, and writes one WAV per cue.

`POST /api/projects/:id/mix` lays the dubbed cues over the source clip at
their start times. The source becomes the background at `background_volume`;
with `ducking` on it dips to 35 % under the voice with 100 ms ramps. The
result is mono at the source's sample rate and runs to the end of the last
cue even when it passes the source. The file is stored as `mix.wav` and
served by the files endpoint.

`POST /api/projects/:id/export?format=video` packages a video project: the
picture is copied (`-c:v copy`), the audio is either the recorded mix
(`audio=mix`, the default; it must exist) or the source's own track
(`audio=original`), and the cues are attached as soft subtitles
(`subtitles=soft`, the default) or left out (`subtitles=none`). Soft
subtitles use `mov_text` in MP4/MOV, SRT in Matroska and WebVTT in WebM;
containers that cannot hold them return an error unless subtitles are turned
off. The output is cut to the project duration, stored as
`exports/export.<container>`, and served by the files endpoint.

## Audiobooks

An audiobook is a chapter/segment tree with no source clip and no timeline.

| Endpoint | Meaning |
| --- | --- |
| `GET/POST /api/audiobooks` | list, or create with JSON `{name, engine_id?, voice_id?}` |
| `POST /api/audiobooks/parse` | JSON `{text, title?, skip_front_matter?}` → `{title, chapters: [{title, segments: [string]}], segments}` |
| `POST /api/audiobooks/import` | multipart `file` (text-based PDF) + `skip_front_matter?` → the same parsed-book shape |
| `GET/PATCH/DELETE /api/audiobooks/:id` | read, update or delete a book |
| `POST /api/audiobooks/:id/synthesize` | multipart; repeated `segment` fields re-run only those segments, `force=1` re-runs every spoken segment → `202 {"job_id": …}` |
| `POST /api/audiobooks/:id/preview` | JSON segment preview; returns a WAV and writes nothing |
| `POST /api/audiobooks/:id/export` | multipart `format=wav\|mp3\|mp3-split\|m4b`, optional `bitrate` (16–128 kbps) → `202` |
| `GET /api/audiobooks/:id/segments/:segment/audio` | cached segment audio (MP3, or WAV in older books) |
| `GET /api/audiobooks/:id/files/:name` | a recorded export |

`/import` accepts a text-based PDF up to 64 MB. It runs `pdftotext` when
poppler is installed and otherwise falls back to a pure-Rust extractor;
scanned PDFs have no text layer and return a 400.

`PATCH` accepts `name`, `engine_id`, `voice_id`, `params`, `effect_preset`,
`paragraph_gap_ms` (≤5000), `chapter_gap_ms` (≤10000) and `chapters`. A
segment carries `text`, `voice_id`, `trim`, `gain_db`, `pronunciations`,
`ignore_global_pronounce`, plus server-owned `tts_path`, `tts_duration` and
`status`. Changing text, voice, trim, gain or overrides invalidates that
segment's cache; changing the engine, effect preset or params invalidates the
whole book. Changing the global pronunciation table marks every book's
segments pending.

A synthesis run without an explicit `segment` list skips finished segments
and resumes where the last run stopped; finished segments are saved as they
go, and each one emits a `segment` job event (`{id, path, duration, status}`)
right after it is saved, so a client can play it before the run ends. Export
formats are WAV, MP3 with ID3 chapter marks, a ZIP of one MP3 per chapter,
and M4B (requires `ffmpeg`). The segment cache is 128 kbps, so the export
bitrate is capped there.

## Background jobs

A long generation can outlive the request that started it. Send
`x-laverock-job: 1` with a synthesis or conversion request and the server
answers `202 {"job_id": "…"}` immediately; the work continues in the
background. Jobs live in the server process and their artifacts stay under
`data/jobs/<id>/` for a day.

`GET /api/jobs/:id/events` is an SSE stream: the first frame is a
`snapshot` (`id`, `kind`, `status`, `progress`, `message`, `artifacts`), then
buffered events are replayed and live ones follow until `done` or `error`.
Event kinds are `stage`, `progress`, `audio`, `artifact`, `segment`, `done` and
`error`.
Reconnecting replays what was missed. `POST …/cancel` sets the cancellation
flag; the worker stops between takes.

## System, models and settings

`GET /api/engines` also reports live state per engine: `loaded`, `resident`
(whether it keeps a child process), `pid` for that process, and `backend`
(`onnx`, `audiocpp`, `llama.cpp` or `python`). `GET /api/system` summarises
the same data with memory figures (RSS). `POST /api/engines/:id/unload` frees
the memory without removing anything from disk.

`GET /api/update` reads the release manifest for the configured channel and
returns `{current, latest, available, channel, url, notes, published_at}`.
A missing stable manifest yields `latest: null` and
`reason: "no_stable_release"`.

`GET /api/models`, `POST /api/models/:id/install` and `POST
/api/models/reload` are desktop-only. `GET/POST /api/settings` reads and
writes the download proxy, mirrors, workspace, ffmpeg path, UI language and
update channel. `GET/POST /api/settings/lan` toggles the LAN listener.

Engine parameters are declared per engine by its manifest and validated
server-side against the same list the UI renders; `GET /api/engines` returns
them. Each engine also carries a localized `description` (`{"en": …, "zh":
…}`, or a plain string) for model pickers.

## Example

```sh
curl -X POST http://127.0.0.1:8787/api/engines/sherpa-onnx-zipvoice-distill-int8-zh-en-emilia/synthesize \
  -F text='你好，这是一段测试。' \
  -F prompt=@reference.wav \
  -F prompt_text='参考音频里说的话' \
  -o out.wav
```

Reuse a saved voice instead of uploading the clip every time:

```sh
curl http://127.0.0.1:8787/api/profiles                       # find the id
curl -X POST http://127.0.0.1:8787/api/engines/voxcpm2/synthesize \
  -F text='Hello from a saved voice.' \
  -F profile_id=p1793075127-c66c \
  -o out.wav
```

## OpenAI-compatible API

Clients written against OpenAI's TTS API — the official SDKs, Open WebUI,
Home Assistant, SillyTavern, scripts — work by changing only the base URL.
There are no API keys; `Authorization` is accepted and ignored.

| Method | Path | Description |
| --- | --- | --- |
| GET | `/v1/models` | installed engines plus the `tts-1` aliases |
| GET | `/v1/models/{id}` | one model entry |
| POST | `/v1/audio/speech` | JSON body → audio |

`model` is an installed engine id, or `tts-1` / `tts-1-hd` / `gpt-4o-mini-tts`,
which use the requested voice's engine. `voice` is either a preset id
(`af_heart`, `zm_xiaoni`, …) for preset-voice engines, or a saved voice's
name or id for cloning engines. `response_format` is `wav` (default), `mp3`
or `pcm` (headerless 16-bit little-endian mono). Errors use OpenAI's
`{"error": {"message", "type", "param", "code"}}` shape.

```sh
curl http://127.0.0.1:8787/v1/audio/speech \
  -H 'Content-Type: application/json' \
  -d '{"model":"tts-1","input":"Hello world.","voice":"af_heart","response_format":"mp3"}' \
  -o speech.mp3
```

In the official Python SDK:

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8787/v1", api_key="unused")
resp = client.audio.speech.create(
    model="tts-1", voice="zm_xiaoni", input="你好，世界。"
)
resp.write_to_file("speech.mp3")
```
