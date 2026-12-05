# History

English | [中文](history.zh-CN.md) · [← User manual](index.md)

**History** is the record of everything generated or transcribed on this
machine. Entries are newest first and stay playable, downloadable and
editable. History keeps at most 100 entries or 1 GiB, whichever comes first;
older entries are removed automatically.

## Finding an entry

- **Search** matches the text, the source name and the engine name.
- **Filter chips** narrow the list by task: All, Speech, Music, Transcription,
  Voice conversion, Voice design and Audio tools. Chips with no entries are
  hidden.
- **Variants** from one multi-take request are grouped under a *N takes*
  header, with each take labelled `take #n`.
- Music entries show their editing route (Cover, Repaint, Complete, Lego,
  Extract, Init audio, Inpaint) when it is not plain text-to-music.
- Transcript entries show the name of the source clip.

## What you can do

### Generated audio

- **Play** the result in place.
- **Download WAV** or **Download MP3**.
- **Download source** for a voice-conversion entry — the original clip is
  kept next to the conversion.
- **Edit effects** opens the post-processing editor with the entry's current
  chain. Applying a chain writes a `processed.wav` next to the original; the
  original `audio.wav` is never modified. **Revert** drops the processed
  rendering and returns to the original.
- **Delete** one entry, or **Clear all**.
- Entries with timed cues offer **Download SRT** and **Download VTT**.

### Transcripts

- The text is shown in the card; **Copy** puts it on the clipboard.
- **Download TXT**, and **Download SRT/VTT** when the recognition model
  produced timed cues.
- **Delete** removes the text entry.

## Post-processing in history

The effect editor is the same one used on **Synthesize**. You can build a
chain, save it as a named preset, or apply an existing preset. Effects run in
order and operate on the complete audio, so a speed change also changes the
entry's duration. The chain is recorded on the entry, so reopening the
editor shows what was applied. Only one processed rendering is kept per
entry; applying again replaces it.

## Tips

- **Search by the source clip name** when you remember what you fed in but
  not the engine.
- **Use the task chips** to separate speech from music and transcripts.
- **Download the original before experimenting** if you want a guaranteed
  copy; revert restores it, but deleting the entry removes both versions.
- **History is not a library.** Voices and takes live in their own pages;
  deleting a history entry does not touch them.
- **Clear all is permanent.** It removes every entry, including transcripts.

## Limits

- At most 100 entries or 1 GiB; the oldest entries are pruned first.
- Processed audio is stored beside the original and counts toward the cap.
- A transcript's SRT/VTT downloads need timed cues; a manual transcript edit
  in the recording library clears them.
- History does not include audio-tool results, which are temporary job
  artifacts.

## Related

- [Synthesize](synthesize.md) — where most audio entries come from.
- [Transcribe](transcribe.md) — where transcript entries come from.
- [Music](music.md) — entries with editing routes.
- [Convert](convert.md) — entries that keep their source clip.
- [HTTP API](../api.md#history) — `/api/history*` endpoints.
