# Convert

English | [中文](convert.zh-CN.md) · [← User manual](index.md)

**Convert** changes the speaker of an existing recording while keeping its
words, timing and delivery. It is voice conversion, not speech synthesis:
nothing is re-read from text, so the result keeps the source's rhythm and
emotion.

## Walkthrough

### 1. Pick a conversion engine

**Conversion engine** lists installed engines whose task is voice
conversion. Seed-VC is the bundled option. Its hint explains the available
conversion routes:

| Route | Use |
| --- | --- |
| `v2_vc` | Recommended speech route |
| `v1_whisper_bigvgan_vc` | Alternative vocoder |
| `v1_xlsr_hift_vc` | Alternative vocoder |
| `v1_svc` | Singing voice conversion |

### 2. Add the source audio

Record or upload the speech to convert. The source should be:

- **One speaker.** Overlapping voices cannot be separated by the converter.
- **Clean and close.** Little room noise, music or reverb.
- **At least 0.5 seconds.** Longer audio takes proportionally longer.

Browser recordings become 24 kHz mono WAV; uploaded WAV files are decoded as
they are.

### 3. Pick the target voice

Choose a saved voice from **Target voice**. **Preview** plays the reference
the engine will condition on. If nothing fits, create a 3–10 s reference in
[Voices](voices.md) first.

### 4. Set engine options

Controls below the voice come from the model's own spec (for Seed-VC, mainly
the conversion route). Unknown or out-of-range values are rejected by the
server.

### 5. Convert

Press **Start conversion**. The run is a background job: a long clip keeps
converting while you switch pages, and the progress bar reflects the
engine's stages. Finished audio appears as a result card with WAV and MP3
downloads.

The source clip is kept with the history entry, so you can compare it with
the conversion later. Conversions appear in [History](history.md) with the
`vc` task filter.

## Tips

- **Garbage in, garbage out.** Conversion copies the source's noise and
  room sound; clean the clip first if needed.
- **Trim silence before a long conversion.** It saves time and avoids odd
  artifacts at the edges.
- **Match the route to the material.** `v1_svc` is for singing; the speech
  routes are for spoken audio.
- **The reference sets the target timbre, not the words.** Use a clear
  reference of the speaker you want.

## Limits

- Source audio must be at least 0.5 s and at most 200 MB.
- Only engines with the `vc` or `svc` task accept conversion; a speech engine
  returns an error.
- Conversion speed depends on the source length and the machine; a long clip
  is best left as a background job.
- The target voice must be a saved voice; preset voices do not provide a
  reference clip for conversion.

## Related

- [Voices](voices.md) — create the target reference.
- [Recording library](captures.md) — clean up the source clip first.
- [History](history.md) — compare the source and the converted result.
- [HTTP API](../api.md#voice-conversion) — `POST /api/engines/:id/convert`.
