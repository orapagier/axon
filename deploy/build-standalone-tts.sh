#!/usr/bin/env bash
# Build the standalone axon-local-tts: one Linux executable with a Kokoro
# voice (af_sarah) embedded — no model directory to install. Runs the on-device
# HTTP service on the laptop with zero flags; the server's worker keeps using
# the slim deploy build with its installed Piper voice.
#
#   ./deploy/build-standalone-tts.sh [path-to-model-dir]
#
# The model dir defaults to the one the laptop service already uses. Needs a
# Kokoro layout (model.onnx/model.int8.onnx + voices.bin + tokens.txt +
# espeak-ng-data/). Output: target/release/axon-local-tts (~150 MB).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODEL_DIR="${1:-$HOME/.local/share/axon-local-tts/models/kokoro-int8-en-v0_19}"

if [ ! -f "$MODEL_DIR/tokens.txt" ] || [ -z "$(find "$MODEL_DIR" -maxdepth 1 -name '*.onnx' -print -quit)" ]; then
    echo "❌ $MODEL_DIR is not a Kokoro model directory (needs tokens.txt + *.onnx)" >&2
    echo "   Download one from https://github.com/k2-fsa/sherpa-onnx/releases/tag/tts-models" >&2
    echo "   (e.g. kokoro-int8-en-v0_19.tar.bz2) and extract it first." >&2
    exit 1
fi

TAR="$ROOT/target/voice.tar"
mkdir -p "$(dirname "$TAR")"
echo "📦 Packing $MODEL_DIR → $TAR"
tar -C "$MODEL_DIR" -cf "$TAR" .

echo "🔧 Building (embedded voice, release)…"
AXON_TTS_VOICE_TAR="$TAR" cargo build --release -p axon-local-tts --manifest-path "$ROOT/Cargo.toml"

BIN="$ROOT/target/release/axon-local-tts"
echo "✅ $BIN"
echo "   Run it anywhere:  $BIN            # HTTP on 127.0.0.1:8765, af_sarah"
echo "   As a service:     see deploy/axon-local-tts.service"
