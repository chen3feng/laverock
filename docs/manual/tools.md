# Audio tools

English | [中文](tools.zh-CN.md) · [← User manual](index.md)

**Audio tools** cleans up a clip without adding it to the recording library.
It removes background noise, separates vocals from accompaniment, or does
both. Results are temporary job artifacts, not history entries.

## Walkthrough

### 1. Add audio

Record or upload a **WAV**. The tools page accepts WAV only, up to 30 minutes
and 200 MB. Other formats are not decoded here; use
[Subtitles](subtitles.md) or a converter if you need MP3 input.

### 2. Choose a mode

| Mode | Result |
| --- | --- |
| **Denoise** | Keeps the voice, removes steady background noise |
| **Keep vocals** | Removes the instrumental accompaniment |
| **Keep instrumental** | Removes the voice, keeps the backing track |
| **Vocals + instrumental (ZIP)** | Both stems, plus a ZIP bundle |

The page shows which modes are available. They need the optional **Voice
cleanup** model (about 165 MB); install it on **Models** if the mode is
disabled.

### 3. Process

Press **Start processing**. The work runs as a background job, so a long
separation can be cancelled and survives a page refresh. A progress bar and
stage label show what is happening. Vocal separation runs at roughly twice
real time.

### 4. Listen and download

The result card compares **Before** and **After**. Download the stem you
need; `Vocals + instrumental` also offers `stems.zip`. Results live in the
job directory and are cleaned up after 24 hours. Nothing is added to
**History** or the **Recording library**.

## Tips

- **Use the library for material you want to keep.** The tools page is for a
  one-off cleanup; the library keeps the original and the processed version
  and lets you revert.
- **Denoise before separating.** Cleaner input gives cleaner stems.
- **Expect some artifacts.** Separation is a model estimate; bleed between
  stems is normal on dense mixes.
- **Do not use this for reference clips longer than needed.** Trim to the
  useful part first; separation time scales with length.

## Limits

- WAV only, at most 30 minutes and 200 MB.
- Requires the optional voice-cleanup model; without it the page reports the
  missing component.
- Results are ephemeral (24 hours) and are not searchable in History.
- Processing runs on the CPU and can take about twice the clip length for
  separation.

## Related

- [Recording library](captures.md) — persistent cleanup with revert.
- [Models](../models.md) — install the voice-cleanup model.
- [HTTP API](../api.md#audio-tools) — `POST /api/tools/enhance`.
