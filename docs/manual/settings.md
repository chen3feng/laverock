# Settings

English | [中文](settings.zh-CN.md) · [← User manual](index.md)

**Settings** holds machine-level options: interface language, download
network, storage locations, ffmpeg, the global pronunciation table, phone
remote control, resource usage and app updates. Most of this page is
desktop-only; a paired phone can change its own interface language but not
the machine's network, model or download settings.

## Interface language

Choose **Follow system**, **中文** or **English**. The choice is saved on the
device. An explicit choice on the desktop is also stored as the machine
default for newly paired phones. Engine parameter labels, model descriptions
and server validation messages follow the same language.

## Downloads

**Proxy** — **Follow system proxy** (default) uses the browser's proxy;
**Manual** accepts an `http`, `https`, `socks5` or `socks5h` URL;
**No proxy** forces a direct connection. PAC scripts are not evaluated.

**Hugging Face mirror** and **PyPI mirror** change where model files and
Python packages are fetched. They affect download scripts only, never local
inference. Use them when the default endpoints are slow or unreachable.

**Workspace directory** — optional. When set, models live in
`<workspace>/models` and virtual environments in `<workspace>/tools`, so
multi-gigabyte files can sit on a larger drive. Voices, history and projects
stay in the data directory. It applies immediately; loaded engines are
unloaded and reload on next use.

**Models directory** — optional. Points directly at the model library:
engine folders sit inside it and new models install there. It wins over the
workspace directory and `LAVEROCK_MODELS_DIR`, while virtual environments
stay wherever the workspace or the default puts them. The desktop app shows
a **Browse…** button; a browser or phone can only type the path. Useful for
reusing a library already downloaded on another drive. It applies
immediately; loaded engines are unloaded and reload on next use.

**ffmpeg path** — optional. Point it at the `ffmpeg` executable or a
directory containing `ffmpeg` and `ffprobe`. It is used for video and
compressed-audio import and for video export. When empty, `LAVEROCK_FFMPEG`
is checked, then `PATH`. The page shows whether ffmpeg was found.

The panel also shows the current models, tools and scripts directories.

## Global pronunciation overrides

This table applies to the **Synthesize** page, **Audiobooks** and the
**OpenAI-compatible API**. It replaces text literally and does not understand
context, so:

- Put whole words or phrases here, not single heteronyms. For example
  `都城 => dū chéng`, not `都 => dū`.
- Use a per-request or per-segment override when the reading depends on
  context.
- One `original => replacement` per line; lines starting with `#` are
  comments. The replacement may be a homophone, a synonym, or toned pinyin.

Saving a change applies to new synthesis immediately. Existing audiobook
segments are marked for regeneration because their spoken text may have
changed. See [Pronunciation](../models.md#pronunciation) for the full syntax
and the homophone mechanism.

## Phone remote

**LAN access** opens a second listener on the local network. **Show pairing
QR code** produces a QR code and a six-digit code; scanning or entering them
pairs a phone, which then uses the same interface over HTTPS. Paired devices
are listed here and can be revoked individually.

The phone cannot change network, model or download settings; those stay on
the computer. The LAN listener is not exposed to the internet. See
[Phone remote](../remote.md) for pairing, certificates and security details.

## Resources

The **Resources** panel shows the server process's memory, the runtimes in
use, and any resident child processes. **Unload all** releases every loaded
model from memory without removing it from disk; the next synthesis loads it
again. Unloading is useful before a large job or when the machine is under
memory pressure.

## About and updates

The **About** card shows the version and license. On desktop:

- **Update channel** — **Include pre-releases** (alpha/beta) or **Stable
  releases only**. While the project is in alpha, pre-release is the useful
  channel; there is no stable manifest until the first stable release.
- **Check for updates** reports whether a newer build exists.
- **Download and install** downloads the update and restarts the app. A
  browser build shows a link to the releases page instead.

Updates are signed; see [Development](../development.md#tests) for how the
release manifests are produced.

## Tips

- **Set the workspace before installing large models.** Moving them later
  means re-downloading or copying multi-gigabyte directories.
- **Use a mirror for slow downloads.** A mirror changes only the download
  path, not the model or inference.
- **Keep ffmpeg configured** if you work with video or MP3 sources.
- **Unload models between projects** if you switch between large engines and
  need the memory.
- **Review the global table before batch jobs.** A bad rule affects every
  audiobook segment and API call.

## Limits

- Network, model and download settings are desktop-only.
- Changing the workspace or models directory unloads loaded engines.
- Global pronunciation changes invalidate existing audiobook audio; the next
  generation re-synthesizes it.
- Update installation is a desktop feature; the browser build links to the
  releases page.

## Related

- [Configuration](../configuration.md) — environment variables and data
  directories in detail.
- [Phone remote](../remote.md) — pairing, HTTPS and security.
- [Models](../models.md) — installing and removing engines.
- [Development](../development.md) — update signing and release workflow.
