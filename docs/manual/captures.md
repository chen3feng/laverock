# Recording library

English | [中文](captures.zh-CN.md) · [← User manual](index.md)

**Recording library** holds every recording and upload as a **take**. A take
keeps its audio, transcript and quality warnings, and one or more takes can
be combined into a saved voice. Takes are never consumed: deleting a voice
leaves its takes in the library.

## Adding a take

Press **Add take**, then record with the microphone or upload a WAV. Browser
recordings become 24 kHz mono WAV.

- A recording is transcribed automatically when a speech-recognition model
  is installed; an uploaded file can be transcribed from the take after it
  is added. You can edit the transcript later.
- **Voice cleanup** can run while the take is added:
  - **Denoise** removes steady background noise.
  - **Remove background music** separates the voice from music.
  - **Denoise + remove background music** runs both.
- Cleanup models are an optional download (about 165 MB). If they are
  missing, the page says so and keeps the original audio.

## Quality warnings

Each take is analysed and labelled with issues worth fixing before cloning:

| Warning | Meaning |
| --- | --- |
| No transcript | Cloning engines that need a reference transcript cannot use it |
| Short | Under 1.5 s; 3–10 s works best |
| Long | Over 15 s; synthesis is slower and the extra audio is cut anyway |
| Clipped | The recording hit 0 dB and distorts |
| Pause | A silence of 0.8 s or more inside the clip |
| Quiet | Peak level is very low |

Warnings are advisory. A take with a warning can still be used; fix it if the
clone sounds wrong.

## Working with takes

- **Listen** to any take in place.
- **Edit** its name and transcript. A manual transcript edit clears timed
  cues because they no longer match.
- **Transcribe** re-runs recognition with the installed model.
- **Export subtitles** downloads the stored timed cues as SRT or WebVTT.
- **Voice cleanup** opens the compare dialog: the original upload is always
  kept, so every enhancement can be re-run or reverted. Removing background
  music takes roughly as long as the clip.
- **Delete** removes the take from the library and from every voice that
  used it.
- **De-duplicate** finds byte-identical takes and removes the newer copies,
  repointing voices to the survivor.

## Building a voice from takes

Tick one or more takes, then press **New voice from selected**. Give the
voice a name and save it. The page shows how much audio the current engine
will actually use (usually the first 10–15 s); takes beyond that limit are
still stored, but only the first part conditions the clone. See
[Voices](voices.md) for reference length and export.

## Tips

- **Record a few seconds of silence, then speech.** Trimming removes the
  silence, and the contrast makes cleanup more effective.
- **One take per emotion.** A calm and an excited take can be combined, but
  a consistent reference usually clones better.
- **Fix clipping at the source.** Clipping cannot be repaired by cleanup.
- **Use the compare dialog.** Listen to original and processed before
  committing; the original is always available.

## Limits

- Uploads are WAV; browser recordings are converted to 24 kHz mono.
- Voice cleanup and separation run on the CPU and can take about real time.
- A take belongs to the library, not to a voice: deleting a voice does not
  delete its takes, and deleting a take updates every voice that used it.
- Timed cues come from the recognition model. A manual transcript edit drops
  them.

## Related

- [Voices](voices.md) — combine takes and set the reference length.
- [Transcribe](transcribe.md) — full transcription workspace and model
  choice.
- [Audio tools](tools.md) — clean up a clip without adding it to the library.
- [Models](../models.md) — the optional voice-cleanup model.
- [HTTP API](../api.md#recording-library) — `/api/captures*` endpoints.
