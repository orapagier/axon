#!/bin/bash
#
# Installs the Piper offline TTS voices into Axon's data dir, so server-side
# spoken replies work (Settings → Voice Replies → tts.piper.enabled). Synthesis
# runs in the `axon-local-tts --stdio` worker process that the agent spawns on
# demand (sherpa-onnx driving the voice models); there is no standalone engine
# binary to install, only voice model directories (each a sherpa-onnx
# `tts-models` release tarball extracted as-is). The same worker binary is the
# optional on-device engine — see tools/local-tts/README.md. Idempotent — safe
# to re-run, skips voices already installed. Bundled and auto-run (with the
# en_US-hfc_female-medium default) by deployaxongcp.sh after every deploy. Run
# it directly for local dev or to add extra voices beyond that default:
#   local dev (Git Bash):  bash deploy/setup-piper.sh
#   server (over SSH):     ssh user@host 'bash -s' < deploy/setup-piper.sh
#
# Voice ids to install are given as args (default: en_US-hfc_female-medium).
# Browse more at https://github.com/k2-fsa/sherpa-onnx/releases/tag/tts-models
# — tarball names are vits-piper-<lang>_<REGION>-<name>-<quality>, e.g.
# vits-piper-en_US-lessac-medium.tar.bz2. (The old rhasspy/piper-voices HF
# layout no longer works: the 2023 piper binary it was built for is dead, and
# current HF voice exports are incompatible with it anyway.)
#
# Upgrading from the old binary-based install: the previous files at
# <data>/piper (the piper exe, .so/.dll libs, *.onnx voice files) are simply
# ignored by the new engine; delete them after extracting at least one voice.
set -e

VOICES=("$@")
if [ ${#VOICES[@]} -eq 0 ]; then
    VOICES=("en_US-hfc_female-medium")
fi

# Mirrors axon_core::data_dir(): AXON_DATA_DIR when set, else the platform
# local-data dir joined with "axon-mcp".
if [ -n "$AXON_DATA_DIR" ]; then
    DATA_DIR="$AXON_DATA_DIR"
elif [ -n "$LOCALAPPDATA" ]; then
    DATA_DIR="$LOCALAPPDATA/axon-mcp"
elif [ "$(uname -s)" = "Darwin" ]; then
    DATA_DIR="$HOME/Library/Application Support/axon-mcp"
else
    DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/axon-mcp"
fi
PIPER_DIR="$DATA_DIR/piper"
MODELS_DIR="$PIPER_DIR/models"
mkdir -p "$MODELS_DIR"
echo "Installing into: $MODELS_DIR"

# ── Voice models ──
# Each voice is one tarball extracted into its own subdirectory (model.onnx +
# tokens.txt + espeak-ng-data/ — exactly what tts::piper_voices_in scans for).
# Downloads land in a .part file and the voice directory is renamed into place
# only after the archive verifies, so an interrupted run never leaves a
# half-voice behind.
for voice in "${VOICES[@]}"; do
    dest="$MODELS_DIR/$voice"
    if [ -f "$dest/tokens.txt" ] && ls "$dest"/*.onnx >/dev/null 2>&1; then
        echo "Voice already installed: $voice"
        continue
    fi
    url="https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-$voice.tar.bz2"
    tmp="$(mktemp -d)"
    echo "Downloading voice $voice..."
    if curl -sL --fail -o "$tmp/voice.tar.bz2" "$url"; then
        tar -xjf "$tmp/voice.tar.bz2" -C "$tmp"
        # The archive extracts a single top-level dir (e.g.
        # vits-piper-en_US-lessac-medium/); move it into place under the
        # user-facing voice id.
        mv "$tmp"/vits-piper-* "$dest"
        rm -rf "$tmp"
        echo "Installed voice: $voice"
    else
        rm -rf "$tmp"
        echo "Failed to download voice: $voice (check the id spelling — see the tts-models release page)" >&2
        exit 1
    fi
done

echo ""
echo "Done. Server Piper speaks installed voices automatically while"
echo "tts.piper.enabled is on. Pick the voice under Settings -> Voice Replies"
echo "(tts.piper.voice; installed: ${VOICES[*]})."
