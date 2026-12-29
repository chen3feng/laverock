#!/usr/bin/env python3
"""Write the Tauri updater manifest for a release.

The release workflow downloads the signed bundles from the build jobs and
calls this script to produce `latest.json`. The file is published both on
the versioned release and on the fixed `updater` release, which is the
stable URL the app checks:

  https://github.com/<owner>/<repo>/releases/download/updater/latest.json

A stable release also writes `latest-stable.json` (the workflow copies the
same manifest), so users who disabled pre-release updates keep a manifest
that never points at an alpha.

  python3 scripts/make-update-manifest.py \
      --artifacts artifacts --version 0.3.0 --tag v0.3.0 \
      --repo chen3feng/laverock --output latest.json

"""

from __future__ import annotations

import argparse
import datetime as dt
import json
from pathlib import Path
from urllib.parse import quote


def find_one(root: Path, pattern: str) -> Path:
    matches = sorted(root.rglob(pattern))
    if not matches:
        raise SystemExit(f"no {pattern!r} found under {root}")
    if len(matches) > 1:
        names = ", ".join(str(p.relative_to(root)) for p in matches)
        raise SystemExit(f"expected one {pattern!r}, found: {names}")
    return matches[0]


def signature(artifact: Path) -> str:
    sig = artifact.with_name(artifact.name + ".sig")
    if not sig.is_file():
        raise SystemExit(f"missing signature for {artifact.name}: {sig}")
    text = sig.read_text(encoding="utf-8").strip()
    if not text:
        raise SystemExit(f"empty signature: {sig}")
    return text


def release_url(repo: str, tag: str, artifact: Path) -> str:
    return (
        f"https://github.com/{repo}/releases/download/"
        f"{quote(tag, safe='')}/{quote(artifact.name, safe='')}"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--version", required=True, help="semver, e.g. 0.3.0")
    parser.add_argument("--tag", required=True, help="release tag, e.g. v0.3.0")
    parser.add_argument("--repo", required=True, help="owner/repo")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--notes", default="", help="release notes shown by the updater")
    args = parser.parse_args()

    root = args.artifacts.resolve()
    if not root.is_dir():
        raise SystemExit(f"artifact directory does not exist: {root}")

    # The macOS updater bundle is the .app tarball. On Windows the NSIS
    # installer itself is the updater artifact; Tauri signs it in place as
    # `<installer>.exe.sig` (older versions wrapped it in a .nsis.zip).
    # On Linux Tauri 2.12 signs the AppImage in place as
    # `<AppImage>.sig`; the v2 updater installs the AppImage directly.
    macos = find_one(root, "*.app.tar.gz")
    windows = find_one(root, "*-setup.exe")
    linux = find_one(root, "*.AppImage")

    manifest = {
        "version": args.version,
        "notes": args.notes,
        "pub_date": dt.datetime.now(dt.timezone.utc)
        .replace(microsecond=0)
        .isoformat()
        .replace("+00:00", "Z"),
        "platforms": {
            "darwin-aarch64": {
                "signature": signature(macos),
                "url": release_url(args.repo, args.tag, macos),
            },
            "windows-x86_64": {
                "signature": signature(windows),
                "url": release_url(args.repo, args.tag, windows),
            },
            "linux-x86_64": {
                "signature": signature(linux),
                "url": release_url(args.repo, args.tag, linux),
            },
        },
    }

    args.output.write_text(
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(
        f"wrote {args.output} for {args.version}: "
        f"darwin-aarch64={macos.name}, windows-x86_64={windows.name}, "
        f"linux-x86_64={linux.name}"
    )


if __name__ == "__main__":
    main()
