#!/bin/bash
#
# Optional on-device TTS for the Axon dashboard.
#
# Installs a small native service (crates/axon-local-tts) that runs on the
# machine you browse from. The dashboard probes 127.0.0.1:8765 on load and uses
# it for voice replies before the server's Piper/cloud ladder — no model
# download in the browser and no server work. Run this on every device you use
# the dashboard from; devices without it fall back automatically.
#
#   bash tools/local-tts/install.sh
#
# Idempotent: re-running rebuilds/reinstalls the binary and leaves the model
# and service in place. The default is the fast Piper en_US-amy-medium voice
# (~60 MB); set AXON_LOCAL_TTS_VOICE to another Piper voice id or a Kokoro id
# (e.g. kokoro-int8-en-v0_19) to use that one.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN_DIR="${HOME}/.local/bin"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
MODEL_ROOT="${AXON_LOCAL_TTS_MODEL_ROOT:-$DATA_HOME/axon-local-tts/models}"
# Piper is the low-latency default: a warm sentence synthesizes in ~0.1 s,
# versus ~2–3 s for Kokoro on a laptop CPU. Set AXON_LOCAL_TTS_VOICE to a
# Kokoro id to use Kokoro instead.
VOICE="${AXON_LOCAL_TTS_VOICE:-en_US-amy-medium}"
# Which speaker to use. Only Kokoro has multiple; the order is echoed at the
# end of this script. Piper voices ignore it.
SID="${AXON_LOCAL_TTS_SID:-0}"
MODEL_DIR="$MODEL_ROOT/$VOICE"
# Kokoro tarballs are named after the id; Piper tarballs carry the vits-piper-
# prefix but extract into that same prefixed directory.
case "$VOICE" in
    kokoro*) TAR_NAME="$VOICE" ;;
    *)       TAR_NAME="vits-piper-$VOICE" ;;
esac
MODEL_URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/${TAR_NAME}.tar.bz2"
PORT="${AXON_LOCAL_TTS_PORT:-8765}"
UNIT_DIR="$HOME/.config/systemd/user"
UNIT="$UNIT_DIR/axon-local-tts.service"

if ! [[ "$SID" =~ ^[0-9]+$ ]]; then
    echo "AXON_LOCAL_TTS_SID must be a number, got: $SID" >&2
    exit 1
fi

echo "Repo:   $REPO_ROOT"
echo "Model:  $MODEL_DIR"
echo "Sid:    $SID"
echo "Port:   $PORT"

# ── Model ── one sherpa-onnx tts-models tarball, extracted as-is. Downloads to
# a temp dir and moves into place only after extraction succeeds, so an
# interrupted run never leaves a half-voice behind.
if [ -f "$MODEL_DIR/model.onnx" ] || ls "$MODEL_DIR"/*.onnx >/dev/null 2>&1; then
    echo "Voice already installed: $VOICE"
else
    mkdir -p "$MODEL_ROOT"
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    echo "Downloading $VOICE (~60 MB)..."
    curl -L --fail -o "$tmp/voice.tar.bz2" "$MODEL_URL"
    tar -xjf "$tmp/voice.tar.bz2" -C "$tmp"
    mv "$tmp/$TAR_NAME" "$MODEL_DIR"
    rm -rf "$tmp"
    trap - EXIT
    echo "Installed voice: $VOICE"
fi

# ── Binary ── built from this checkout so the local engine and the server
# engine stay on the same sherpa-onnx version.
echo "Building axon-local-tts (release)..."
cargo build --release -p axon-local-tts --manifest-path "$REPO_ROOT/Cargo.toml"
mkdir -p "$BIN_DIR"
install -m 0755 "$REPO_ROOT/target/release/axon-local-tts" "$BIN_DIR/axon-local-tts"
echo "Installed: $BIN_DIR/axon-local-tts"

# ── Service ── systemd user unit on Linux; elsewhere print the run command.
if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
    mkdir -p "$UNIT_DIR"
    cat > "$UNIT" <<EOF
[Unit]
Description=Axon local TTS (on-device speech for the dashboard)
After=network.target

[Service]
Type=simple
ExecStart=$BIN_DIR/axon-local-tts --model-dir $MODEL_DIR --sid $SID --idle-unload 600 --port $PORT
Restart=on-failure
RestartSec=2

[Install]
WantedBy=default.target
EOF
    systemctl --user daemon-reload
    systemctl --user enable axon-local-tts.service
    # restart, not enable --now: on a re-run (e.g. to change --sid) the unit
    # file changed under a running service, and the old process must go.
    systemctl --user restart axon-local-tts.service
    echo "Service enabled: axon-local-tts.service"
    systemctl --user --no-pager --lines=0 status axon-local-tts.service || true
else
    echo "No systemd user session found. Start it manually:"
    echo "  $BIN_DIR/axon-local-tts --model-dir $MODEL_DIR --port $PORT"
fi

echo ""
echo "Done. Open the dashboard on this device — it probes http://127.0.0.1:$PORT"
echo "automatically and falls back to the server when this service is absent."
if [[ "$VOICE" == kokoro* ]]; then
    echo ""
    echo "Voices (sid → name): 0 af · 1 af_bella · 2 af_nicole · 3 af_sarah ·"
    echo "  4 af_sky · 5 am_adam · 6 am_michael · 7 bf_emma · 8 bf_isabella ·"
    echo "  9 bm_george · 10 bm_lewis"
    echo "To switch, re-run with e.g.:  AXON_LOCAL_TTS_SID=6 bash tools/local-tts/install.sh"
fi
