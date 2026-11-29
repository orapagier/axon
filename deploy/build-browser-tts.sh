#!/bin/bash
#
# Browser-side TTS voice bundles: builds one sherpa-onnx WebAssembly package
# per voice (engine .js/.wasm + that voice's model baked into .data) so the
# dashboard can synthesize replies in the accessing device's browser instead
# of on the server. Mirrors deploy/setup-piper.sh in spirit: one script, the
# same voices, but the artifact runs in the browser rather than in the agent.
#
# Two modes:
#
#   deploy/build-browser-tts.sh --ci
#       Runs INSIDE GitHub Actions (workflow: .github/workflows/browser-tts.yml)
#       or on any machine with emsdk. Produces out/sherpa-tts/ ready to serve.
#       Installs emsdk 4.0.23 and clones sherpa-onnx v1.13.8 (same engine
#       version the agent's Rust crate pins — Cargo.lock — so browser and
#       server voices phonemize identically).
#
#   deploy/build-browser-tts.sh [--stage]
#       Local driver: dispatches the browser-tts workflow, waits for it,
#       downloads the artifact, and uploads the bundles to the server's static
#       dir ($AXON_REMOTE_DIR/core/static/sherpa-tts — served by the agent's
#       ServeDir at /sherpa-tts/...). The agent picks the files up from disk
#       with no restart. --stage additionally leaves a copy in
#       axon-ui/public/sherpa-tts/ for `npm run dev` (gitignored; the deploy
#       tarball would carry it if left there, so remove it before deploying).
#
# The served layout, written by this script:
#   static/sherpa-tts/voices.json          the Settings dropdown list
#   static/sherpa-tts/sherpa-onnx-tts.js   engine config marshalling (shared)
#   static/sherpa-tts/<voice>/             one bundle per voice + config.json
#
# Adding a voice later: append it to VOICES below, push, re-run this script.
# Only the new voice's ~25-80 MB is downloaded by each browser.

set -e

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
SHERPA_TAG=v1.13.8
EMSDK_VER=4.0.23
# tarball-name|model-type|speakers|label  (tarballs from the sherpa-onnx
# `tts-models` release; https://github.com/k2-fsa/sherpa-onnx/releases/tag/tts-models)
VOICES=(
    "vits-piper-en_US-hfc_female-medium.tar.bz2|vits|1|HFC Female (US, Piper medium)"
    "vits-piper-en_US-ryan-medium.tar.bz2|vits|1|Ryan (US, Piper medium)"
    "vits-piper-en_GB-southern_english_female-medium.tar.bz2|vits|1|Southern English Female (UK, Piper medium)"
    "vits-piper-en_GB-alba-medium.tar.bz2|vits|1|Alba (UK, Piper medium)"
    "kitten-nano-en-v0_8-int8.tar.bz2|kitten|8|Kitten Nano v0.8 (8 speakers, int8)"
)

if [ "${1:-}" = "--ci" ]; then
    # ── CI: build every voice bundle into out/sherpa-tts/ ──────────────────
    OUT="$ROOT_DIR/out/sherpa-tts"
    rm -rf "$ROOT_DIR/out"
    mkdir -p "$OUT"

    if [ -z "$SHERPA_DIR" ]; then
        echo "emsdk $EMSDK_VER + sherpa-onnx $SHERPA_TAG..."
        if [ ! -d /opt/emsdk ]; then
            git clone --depth 1 https://github.com/emscripten-core/emsdk.git /opt/emsdk
        fi
        (cd /opt/emsdk && ./emsdk install "$EMSDK_VER" && ./emsdk activate "$EMSDK_VER")
        source /opt/emsdk/emsdk_env.sh
        SHERPA_DIR=/opt/sherpa-onnx
        git clone --depth 1 --branch "$SHERPA_TAG" --recurse-submodules --shallow-submodules \
            https://github.com/k2-fsa/sherpa-onnx.git "$SHERPA_DIR"
    fi

    ASSETS="$SHERPA_DIR/wasm/tts/assets"
    first=1
    for entry in "${VOICES[@]}"; do
        IFS='|' read -r tarball type speakers label <<< "$entry"
        id="${tarball%.tar.bz2}"
        echo "── Building $id ($type)..."
        rm -rf "$ASSETS" /tmp/btts-voice && mkdir -p "$ASSETS" /tmp/btts-voice
        curl -fsSL -o /tmp/btts-voice/v.tar.bz2 \
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/$tarball"
        tar xjf /tmp/btts-voice/v.tar.bz2 -C /tmp/btts-voice
        src="/tmp/btts-voice/$id"
        cp "$src/tokens.txt" "$ASSETS/"
        cp -r "$src/espeak-ng-data" "$ASSETS/"
        if [ "$type" = "kitten" ]; then
            cp "$src/model.int8.onnx" "$ASSETS/model.onnx"
            cp "$src/voices.bin" "$ASSETS/"
        else
            # Inner dir = tarball base name; the .onnx drops the vits-piper-
            # prefix (vits-piper-en_US-libritts_r-medium/en_US-libritts_r-medium.onnx).
            cp "$src/${id#vits-piper-}.onnx" "$ASSETS/model.onnx"
        fi
        # Same build dir, code unchanged — only assets differ, and the packager
        # runs at link time, so force the relink to repackage the new assets.
        [ "$first" = 1 ] || rm -f "$SHERPA_DIR"/build-wasm-simd-tts/sherpa-onnx-wasm-main-tts.*
        first=0
        (cd "$SHERPA_DIR" && ./build-wasm-simd-tts.sh)
        inst="$SHERPA_DIR/build-wasm-simd-tts/install/bin/wasm/tts"
        mkdir -p "$OUT/$id"
        cp "$inst/sherpa-onnx-wasm-main-tts.js" "$OUT/$id/"
        cp "$inst/sherpa-onnx-wasm-main-tts.wasm" "$OUT/$id/"
        cp "$inst/sherpa-onnx-wasm-main-tts.data" "$OUT/$id/"
        printf '{"type":"%s","speakers":%s}\n' "$type" "$speakers" > "$OUT/$id/config.json"
        echo "   ✓ $(du -sh "$OUT/$id" | cut -f1)"
    done
    cp "$SHERPA_DIR/wasm/tts/sherpa-onnx-tts.js" "$OUT/"

    # voices.json for the Settings dropdown
    {
        echo '['
        sep=
        for entry in "${VOICES[@]}"; do
            IFS='|' read -r _ _ speakers label <<< "$entry"
            id="${entry%%|*}"; id="${id%.tar.bz2}"
            printf '%s  {"id": "%s", "label": "%s", "speakers": %s}' "$sep" "$id" "$label" "$speakers"
            sep=",
"
        done
        echo '
]'
    } > "$OUT/voices.json"
    echo "✅ Bundles built: $(du -sh "$OUT" | cut -f1) total in $OUT"
    exit 0
fi

# ── Local driver: dispatch the workflow, ship the artifact to the server ────
command -v gh >/dev/null || { echo "gh CLI required (github.com/cli)"; exit 1; }
command -v gcloud >/dev/null || { echo "gcloud CLI required"; exit 1; }

ENV_FILE="$ROOT_DIR/.deploy.env"
[ -f "$ENV_FILE" ] || { echo "missing $ENV_FILE (see .deploy.env.example)"; exit 1; }
GCP_INSTANCE= GCP_ZONE= GCP_USER= REMOTE_DIR=
while IFS='=' read -r k v; do
    case "$k" in
        AXON_GCP_INSTANCE) GCP_INSTANCE="${v//$'\r'/}" ;;
        AXON_GCP_ZONE) GCP_ZONE="${v//$'\r'/}" ;;
        AXON_GCP_USER) GCP_USER="${v//$'\r'/}" ;;
        AXON_REMOTE_DIR) REMOTE_DIR="${v//$'\r'/}" ;;
    esac
done < "$ENV_FILE"
: "${GCP_INSTANCE:?set in .deploy.env}" "${GCP_ZONE:?set in .deploy.env}" \
    "${GCP_USER:?set in .deploy.env}" "${REMOTE_DIR:?set in .deploy.env}"

BRANCH="$(git -C "$ROOT_DIR" rev-parse --abbrev-ref HEAD)"
echo "🚀 Dispatching browser-tts workflow on $BRANCH (build takes ~30-60 min)..."
gh workflow run browser-tts.yml --ref "$BRANCH" -R "$(gh repo view --json nameWithOwner -q .nameWithOwner)"
sleep 10
RUN_ID=$(gh run list --workflow=browser-tts.yml --limit 1 --json databaseId,status -q '.[0].databaseId')
echo "   run: https://github.com/$(gh repo view --json nameWithOwner -q .nameWithOwner)/actions/runs/$RUN_ID"
while [ "$(gh run view "$RUN_ID" --json status -q .status)" != "COMPLETED" ]; do sleep 60; done
[ "$(gh run view "$RUN_ID" --json conclusion -q .conclusion)" = "SUCCESS" ] || {
    echo "❌ workflow failed — check the run log above"; exit 1; }

rm -rf /tmp/btts-artifact
gh run download "$RUN_ID" -n sherpa-tts -D /tmp/btts-artifact
STAGE=/tmp/btts-artifact/sherpa-tts
echo "✅ Bundles downloaded: $(du -sh "$STAGE" | cut -f1)"

echo "☁️  Uploading to $GCP_INSTANCE:$REMOTE_DIR/core/static/sherpa-tts ..."
gcloud compute ssh "$GCP_USER@$GCP_INSTANCE" --zone "$GCP_ZONE" \
    --command "rm -rf '$REMOTE_DIR/core/static/sherpa-tts'"
gcloud compute scp --recurse "$STAGE" \
    "$GCP_USER@$GCP_INSTANCE:$REMOTE_DIR/core/static/sherpa-tts" --zone "$GCP_ZONE"
echo "✅ Deployed — the agent serves it from disk, no restart needed."

if [ "${1:-}" = "--stage" ]; then
    # Dev copy for `npm run dev` (vite serves public/ at the root). Gitignored —
    # delete before a UI deploy or the tarball grows by ~$(du -sh "$STAGE" | cut -f1).
    rm -rf "$ROOT_DIR/axon-ui/public/sherpa-tts"
    cp -r "$STAGE" "$ROOT_DIR/axon-ui/public/sherpa-tts"
    echo "✅ Staged a dev copy in axon-ui/public/sherpa-tts/"
fi
