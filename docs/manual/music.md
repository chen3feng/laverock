# Music

English | [中文](music.zh-CN.md) · [← User manual](index.md)

**Music** generates songs, background music and sound effects locally. Text
describes the style; lyrics are optional for most engines. Some engines can
also start from an existing song to cover it, repaint a range, complete it,
or work on a single track.

## Walkthrough

### 1. Pick a music engine

The **Music engine** list shows installed models whose task is music:

| Engine | Best for |
| --- | --- |
| ACE-Step 1.5 Turbo | Full songs with lyrics, and source-song editing routes |
| Stable Audio 3 Small Music | Short background music and loops, init-audio and inpainting |
| Stable Audio 3 Small SFX | Short sound effects such as footsteps, impacts and ambience |
| Stable Audio 3 Medium | More complete arrangements and better prompt following |
| YuE2 3B | English-prompt songs; non-commercial weights (CC BY-NC 4.0) |
| MiniMax Music 3 | Full Chinese/English songs; lyrics are required |

The first generation loads several GB of weights and can take tens of
seconds to a few minutes. Later generations reuse the loaded model until it
is unloaded on **Models** or **Settings**.

### 2. Describe the style

**Style description** is required. Describe genre, instruments, mood, vocal
type and tempo, for example *warm folk, acoustic guitar, female vocal,
mid-tempo, nostalgic*. Leave the lyrics empty to generate instrumental music
on engines that allow it.

### 3. Fill in the engine controls

Controls below the description come from the engine manifest. Depending on
the model you may see:

- **Lyrics** — one section per line; empty means instrumental where supported.
- **Duration** — song length in seconds. **Estimate from lyrics** suggests a
  duration from the lyric length.
- **Steps, guidance, seed** — quality and reproducibility controls.
- **Negative prompt** — what to avoid.
- **Task route** — for ACE-Step: `text2music`, `cover`, `cover-nofsq`,
  `repaint`, `complete`, `lego` or `extract`.

The **Source song** card appears when the selected route edits an existing
song. Every route except `text2music` needs an upload.

### 4. Edit an existing song (optional)

Upload a source clip, then choose a route:

| Route | What it does | Extra controls |
| --- | --- | --- |
| Cover | Re-sings the source in the described style | Cover strength, cover noise |
| Cover (no FSQ) | Cover variant without the FSQ stage | Cover strength |
| Repaint | Regenerates a time range | Repaint start/end, mode, strength |
| Complete | Extends or fills out the song | Source conditioning |
| Lego | Generates one track of the song | Track name (e.g. drums, bass) |
| Extract | Pulls one track out of the mix | Track name |

Stable Audio models use **Source audio use** instead of a route name:
**Init audio** conditions generation on the upload, **Inpaint** redraws the
masked ranges. Inpainting needs both a start and an end time, in seconds.

### 5. Choose takes and generate

**Takes** generates one or two versions in a single run. Press **Generate
music**; each result is playable and downloadable, and is added to
[History](history.md) with its route recorded. The last successful request's
description and take count are remembered as a draft; the source clip is not
kept after a reload, so editing routes ask for it again.

## Tips

- **Be concrete in the caption.** Instruments, mood, vocal gender and tempo
  steer the result more than generic quality words.
- **Match the duration to the lyrics.** An estimate is a starting point, not
  a rule; a longer duration leaves room for an intro and a solo.
- **Use takes to explore.** Two takes with the same prompt often differ
  enough to choose between.
- **Non-commercial weights are labelled.** YuE2 is CC BY-NC 4.0; check the
  license note before publishing. Stable Audio models also ask you to read
  their model card before commercial use.
- **Memory matters.** ACE-Step recommends 12 GB of VRAM; MiniMax Music 3
  needs 16 GB of RAM. The app hides models your machine cannot run.

## Limits

- Music results are stereo at the engine's native rate (48 kHz for ACE-Step,
  44.1 kHz for Stable Audio).
- Only speech supports sentence streaming; music requests ignore it.
- A source upload is capped at 200 MB.
- Music generation can take minutes; the job continues if you switch pages.
- `text2music` is the only route that starts from silence. The others reject
  a request without a source clip.
- Some engines ignore controls they do not support (for example ACE-Step
  Turbo ignores guidance and caps diffusion steps).

## Related

- [History](history.md) — every generation, with its route and downloads.
- [Models](../models.md) — music model sizes, licenses and memory needs.
- [HTTP API](../api.md#music) — the same controls through `POST
  /api/engines/:id/synthesize`.
