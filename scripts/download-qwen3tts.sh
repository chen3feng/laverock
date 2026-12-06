#!/usr/bin/env bash
# Install Qwen3-TTS as a Laverock engine on audio.cpp's native runtime.
#
# Qwen3-TTS is a 12 Hz multi-codebook autoregressive TTS model. The
# official package is Python/PyTorch; this installer uses audio.cpp's
# `qwen3_tts` family instead, so there is no Python environment and the
# weights stay resident in the shared audio.cpp server.
#
#   QWEN3TTS_MODE=custom|design|clone   which checkpoint to install
#                                       (custom is the default)
#   QWEN3TTS_PRECISION=q8_0|bf16        weight precision (q8_0 default)
#   QWEN3TTS_PACKAGE=<repo path>        override the GGUF path
#   QWEN3TTS_AC_VERSION=...             pin another audio.cpp release
#
# Disk: Q8_0 CustomVoice/VoiceDesign 2.8 GB, 0.6B Base 2.0 GB (the runtime
# is shared with the other audio.cpp engines and downloaded once, ~1.1 GB
# with the CUDA bundle).
set -euo pipefail

# shellcheck source=laverock-lib.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/laverock-lib.sh"

MODE="${QWEN3TTS_MODE:-custom}"
PRECISION="${QWEN3TTS_PRECISION:-q8_0}"

case "$MODE" in
  custom)
    DIR="qwen3tts-audiocpp-custom"
    MODE_NAME="custom_voice"
    TITLE="Qwen3-TTS 1.7B CustomVoice"
    CAPS='"tts", "preset-voices", "instruct"'
    DEFAULT_PACKAGE="Qwen3-TTS-12Hz-1.7B-CustomVoice-GGUF/qwen3-tts-12hz-1.7b-customvoice"
    SIZE_NOTE="~2.8 GB"
    ;;
  design)
    DIR="qwen3tts-audiocpp-design"
    MODE_NAME="voice_design"
    TITLE="Qwen3-TTS 1.7B VoiceDesign"
    CAPS='"tts", "voice-design", "instruct"'
    DEFAULT_PACKAGE="Qwen3-TTS-12Hz-1.7B-VoiceDesign-GGUF/qwen3-tts-12hz-1.7b-voicedesign"
    SIZE_NOTE="~2.8 GB"
    ;;
  clone)
    DIR="qwen3tts-audiocpp-base"
    MODE_NAME="clone"
    TITLE="Qwen3-TTS 0.6B Base"
    CAPS='"tts", "clone"'
    DEFAULT_PACKAGE="Qwen3-TTS-12Hz-0.6B-Base-GGUF/qwen3-tts-12hz-0.6b-base"
    SIZE_NOTE="~2.0 GB"
    ;;
  *)
    echo "unknown QWEN3TTS_MODE '$MODE' (expected custom, design or clone)" >&2
    exit 1
    ;;
esac

case "$PRECISION" in
  bf16)
    SUFFIX="bf16"
    # The 0.6B Base checkpoint is less than half the size of the 1.7B ones.
    if [ "$MODE" = "clone" ]; then SIZE_NOTE="~2.5 GB"; else SIZE_NOTE="~4.2 GB"; fi
    ;;
  *)    SUFFIX="q8_0"; PRECISION="q8_0" ;;
esac

lv_init "$DIR"

AC_VERSION="${QWEN3TTS_AC_VERSION:-v0.9.7}"
PACKAGE="${QWEN3TTS_PACKAGE:-$DEFAULT_PACKAGE-$SUFFIX.gguf}"
GGUF="$DEST/$(basename "$PACKAGE")"

# 1. Shared audio.cpp runtime (also used by dots, CosyVoice, VoxCPM2,
#    IndexTTS-2 and the music engines).
BIN="$(lv_audiocpp_bin "$TOOLS" "$AC_VERSION" "$MODELS_DIR")"
BACKEND="$(lv_audiocpp_backend)"

# 2. Weights from the official audio.cpp GGUF repo.
lv_hf_download_file audio-cpp/audio.cpp-gguf "$PACKAGE" "$GGUF" 8 \
  "Downloading Qwen3-TTS weights ($PRECISION, $SIZE_NOTE)"

# 3. Manifest. The mode decides the request task (tts/clon/vdes); the
#    default parameters (speaker, instruction, language) come from the
#    kind's built-in set.
lv_stage_key stage_write_manifest
cat > "$DEST/engine.json" <<EOF
{
  "id": "$DIR",
  "kind": "qwen3tts",
  "name": "$TITLE ($PRECISION)",
  "languages": ["zh", "en", "ja", "ko", "de", "fr", "ru", "pt", "es", "it"],
  "capabilities": [$CAPS],
  "qwen3tts": {
    "binary": "$BIN",
    "model": "$(basename "$GGUF")",
    "backend": "$BACKEND",
    "mode": "$MODE_NAME",
    "seed": 42
  }
}
EOF

echo
echo "Qwen3-TTS ($MODE_NAME) installed at $DEST"
echo "Reload the Models page (or restart the server) to pick it up."
