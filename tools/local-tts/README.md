# On-device voice (optional)

`axon-local-tts` is a small native speech service that runs **on the machine you
browse the dashboard from**. It speaks agent replies locally through
[sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) (Piper/VITS or Kokoro), so
audio is free, offline, and starts in ~0.1 s per warm sentence instead of waiting
on the server or a cloud provider.

- It listens on `http://127.0.0.1:8765` by default — loopback only, never
  exposed to the network or shared by the server.
- The dashboard probes it automatically and uses it as the first rung; when it
  is absent, disabled, or slow the reply falls through to server Piper → cloud
  `role = "tts"` → browser voice.
- It is **per device**. The server never installs it for you: run the installer
  once on every laptop/desktop you use the dashboard from.

## Install

Requirements: a Rust toolchain (`cargo`), `curl`, and `tar`. The first run
downloads a ~60 MB voice and builds the release binary.

```bash
cd axon
bash tools/local-tts/install.sh
```

The script:

1. downloads the default voice `en_US-amy-medium` into
   `~/.local/share/axon-local-tts/models/`,
2. builds and installs `~/.local/bin/axon-local-tts`,
3. on Linux with a systemd **user** session: writes and enables
   `~/.config/systemd/user/axon-local-tts.service`, then restarts it with
   `--idle-unload 600` so the model stays warm between replies.

Re-running is safe: it updates the binary and keeps existing voices.

**macOS / no systemd:** the same script installs the binary and prints the
manual command. Run it at login with your own launch agent:

```bash
~/.local/bin/axon-local-tts --model-dir ~/.local/share/axon-local-tts/models/en_US-amy-medium --idle-unload 600 --port 8765
```

**Windows:** use WSL and follow the Linux steps, or build the crate manually
(`cargo build --release -p axon-local-tts`) and run the binary with the same
arguments. The only requirement is that it listens on `127.0.0.1:8765`.

**Headless Linux / start before login:** enable lingering for your user so the
systemd user service starts at boot:

```bash
loginctl enable-linger "$USER"
```

## Pick another voice

The installer defaults to the fast Piper voice. Override it with another Piper
voice id or a Kokoro id from the
[sherpa-onnx `tts-models`](https://github.com/k2-fsa/sherpa-onnx/releases/tag/tts-models)
catalogue:

```bash
# Another Piper voice
AXON_LOCAL_TTS_VOICE=en_US-lessac-medium bash tools/local-tts/install.sh

# Kokoro (slower on a laptop CPU, more natural; speaker ids 0–10)
AXON_LOCAL_TTS_VOICE=kokoro-int8-en-v0_19 AXON_LOCAL_TTS_SID=6 \
  bash tools/local-tts/install.sh
```

Other overrides: `AXON_LOCAL_TTS_PORT` (default `8765`),
`AXON_LOCAL_TTS_MODEL_ROOT` (default `~/.local/share/axon-local-tts/models`),
`AXON_LOCAL_TTS_SID` (speaker id, Kokoro only).

More voices can be installed later from **Settings → Voice Replies** without
re-running the script. The dashboard calls `POST /voices/install`; voices land in
the same models directory and appear in the picker.

## Dashboard behaviour

- **Auto-detection:** on load (and once per minute while ready) the Chat page
  probes `/health`; Settings → Voice Replies shows the engine status, installed
  voices, speaker, and speed.
- **Per-device switch:** on by default. Off means speech never probes or calls
  the local service; Settings can still list and install voices. Voice, speaker,
  speed, and the service URL are stored in that browser's `localStorage`, so
  every device can differ.
- **Browser permission:** Chrome/Edge may gate a public HTTPS dashboard's
  request to loopback behind **Local Network Access**. Open Settings → Voice
  Replies and click **Enable on-device engine** (or **Retry connection**), then
  allow the prompt. Firefox/Safari have no such prompt and usually connect
  directly. The service sends permissive CORS headers for the dashboard origin.
- **Fallback:** an unreachable engine costs one fast connection refusal, not a
  delay on every sentence; a hung engine is capped at 4 s per sentence before
  the server ladder takes over.

## Verify and troubleshoot

```bash
# Service is up and reports the loaded voice
curl -s http://127.0.0.1:8765/health

# Installed voices
curl -s http://127.0.0.1:8765/voices

# Synthesize a test WAV
curl -s -X POST http://127.0.0.1:8765/speak \
  -H 'Content-Type: application/json' \
  -d '{"text":"Axon local voice is working."}' -o /tmp/axon-test.wav
```

Linux service logs:

```bash
systemctl --user status axon-local-tts
journalctl --user -u axon-local-tts -f
```

| Symptom | Fix |
|---|---|
| Settings says "not reachable" | `systemctl --user status axon-local-tts`; start it with `systemctl --user start axon-local-tts`. Check the port with `ss -ltnp \| grep 8765`. |
| Browser blocks the probe | Allow Local network access for the dashboard origin (Chrome), then click **Retry connection**. |
| Old voice still speaks | The dashboard saved a voice override in that browser. Pick **Engine default** or the new voice in Settings → Voice Replies. |
| Service stops after logout | `loginctl enable-linger "$USER"` (Linux), or add a launch agent on macOS. |
| `cargo: command not found` | Install Rust from <https://rustup.rs>, reopen the shell, re-run the installer. |
| Voice download fails | Check the id spelling on the `tts-models` release page; re-running resumes/retries. |

## HTTP API

The service is intentionally small; the dashboard is the only client.

| Method | Route | Purpose |
|---|---|---|
| `GET` | `/health` | `{ok, engine, model_dir, sample_rate, loaded, sid, speed, …}`; `{ok, busy: true}` while synthesizing. |
| `GET` | `/voices` | Installed voices, current voice, speaker/speed defaults, and the voices directory. |
| `POST` | `/voices/install` | `{voice}` → download a catalogue voice. |
| `POST` | `/speak` | `{text, voice?, sid?, speed?}` → `audio/wav`. |
