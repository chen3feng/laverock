# Transcribe

English | [中文](transcribe.zh-CN.md) · [← User manual](index.md)

**Transcribe** turns a recording or audio file into text with timestamps,
using an on-device speech-recognition model. While you record, it also shows
**live dictation**: the current utterance appears as text before you stop.
The finished transcript can be copied or exported as TXT, SRT or WebVTT.

## Walkthrough

### 1. Add audio

Record with the microphone or choose an audio file. Transcription starts
automatically when a file is selected or a recording finishes; there is no
separate button.

While recording, the page decodes the current utterance periodically and
shows the partial text. This **live dictation** uses SenseVoice when it is
installed, because the larger models are too slow to decode every second.
After you stop, the selected recognition model does one final, more accurate
pass and replaces the live text.

### 2. Pick a recognition model

When more than one speech-recognition model is installed, **Recognition
model** lets you choose the one used for the final pass:

| Model | Strength |
| --- | --- |
| SenseVoice Small | Fastest; used for live dictation |
| FireRedASR2 CTC | More accurate, 20+ Chinese dialects, token timestamps |
| FireRedASR2 AED | Most accurate on Mandarin, slowest |
| Qwen3-ASR 0.6B | Broadest language coverage, keeps punctuation |

The choice is remembered in the browser. With a single model installed the
picker is hidden and that model is used.

### 3. Read and export

The result card shows the transcript with a short status label. Use the
**TXT / SRT / VTT** chips to switch views:

- **TXT** — plain text, the default.
- **SRT** — numbered cues with `HH:MM:SS,mmm` timestamps.
- **VTT** — WebVTT cues with `HH:MM:SS.mmm` timestamps.

Copy the current view, download TXT, or download SRT/VTT when timed cues are
available. **Clear** hides the result and drops the selected clip; the
transcript stays in History.

Timed cues come from the model's token timestamps. Models without them fall
back to splitting the clip on pauses, so cue boundaries are less precise.

### 4. Reopen an older transcript

**Recent transcriptions** lists the newest results. Opening one shows its
text and cues again and links to the full entry in [History](history.md),
where you can search, download or delete it.

## Tips

- **Live dictation is for feedback, not the final text.** Always let the pass
  after stop finish; it is the one saved to history.
- **Choose the model for the material.** SenseVoice is fastest; FireRedASR2
  AED is best on Mandarin; Qwen3-ASR covers the most languages and keeps
  punctuation.
- **Record close to the microphone.** A single speaker with little room
  noise transcribes far better than a distant room recording.
- **Every finished transcript is kept.** You can close the page without
  losing it; History has the text and the subtitle downloads.

## Limits

- An upload is capped at 64 MB; the practical limit is usually the model's
  speed, not the file size.
- Live dictation always prefers SenseVoice; installing only a larger model
  disables live partial text but not the final pass.
- SRT/VTT require timed cues. A model without timestamps still produces
  cues by pause splitting, but they may not line up with sentence boundaries.
- Transcripts are stored in History, which keeps at most 100 entries or
  1 GiB.
- Speech recognition runs on the CPU unless the ONNX runtime was built with
  GPU support; see [Development](../development.md#onnx-on-the-gpu).

## Related

- [Recording library](captures.md) — takes are transcribed automatically and
  can be re-transcribed.
- [Subtitles](subtitles.md) — turn a transcript into an editable timeline and
  dub it.
- [Audiobooks](audiobooks.md) — import a TXT book instead of transcribing.
- [Models](../models.md) — speech-recognition model sizes and languages.
- [HTTP API](../api.md#transcription) — `/api/transcribe*` endpoints.
