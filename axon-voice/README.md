# axon-voice

Voice-first Android client for Axon. The app opens straight into the chat
page: type, tap the mic to speak (speak-and-go), say "Hey Axon", or long-press
the power button — all talking to the same agent, tools, and memory the
dashboard uses. The backend is unchanged.

## How it talks to the server

Everything rides the existing dashboard API with `Authorization: Bearer
<AXON_MASTER_KEY>`:

| Purpose | Endpoint |
|---|---|
| Chat | `wss://host/ws` with `Sec-WebSocket-Protocol: axon-ws.<key>` → `{task, session_id}` in, AgentEvent frames out |
| Speech-to-text | `POST /api/audio/transcribe` (multipart WAV) |
| Text-to-speech | `POST /api/audio/speech` (`{text}` → audio stream) |
| Voice settings | `GET /api/settings` + `PUT /api/settings/{key}` (`stt.*`/`tts.*`), `POST /api/audio/models` for the model pickers |
| Connectivity probe | `GET /api/health` |

The app records 16 kHz mono WAV, so the server's `stt.*` / `tts.*` settings
must be configured (same requirement as dashboard voice input/replies) — the
in-app Settings page edits exactly those two groups, mirroring the
dashboard's Voice Input / Voice Replies sections. Spoken replies use the same
server ladder as the dashboard (server Piper → `role = "tts"` pool → `tts.*`
settings) and fall back to Android's built-in TextToSpeech when server TTS
fails. The dashboard's optional on-device engine is a desktop/browser feature
and is not used by this app.

## The three invocation paths

1. **Push-to-talk** — tap the mic in the chat input row; capture auto-stops on
   the ported silence-watcher thresholds (1.4 s quiet / 5 s no speech / 12 s
   cap), and the transcript sends as its own chat message (speak-and-go).
2. **"Hey Axon" always-on** — the wake button in the input row starts a
   microphone foreground service running rustpotter against your personally
   enrolled model (`spot -g -e -t 0.47` tuning; first toggle-on with nothing
   enrolled opens EnrollWakeWordActivity instead of starting the detector —
   there's no shared/default model to fall back to). Wake → "Yes?" → command →
   spoken reply → soft chime reopening a follow-up window with the raised 2×
   bystander RMS bar. Grant the battery-optimization exemption when prompted
   or Doze will eventually kill it. Exchanges land in the same chat thread.
3. **Assistant gesture** — pick Axon under *Settings > Apps > Default apps >
   Digital assistant app*; the power-button/assist gesture then opens the chat
   page already listening (works over the lock screen).

## Building

Requirements: Android SDK (platform 35), NDK, Rust with the
`aarch64-linux-android` target, `cargo-ndk`, and a JDK 17+ (Android Studio's
JBR works).

```powershell
# 1. Wake-word native lib (writes app/src/main/jniLibs/arm64-v8a/librustpotter_jni.so)
$env:ANDROID_NDK_HOME = "$env:LOCALAPPDATA\Android\Sdk\ndk\android-ndk-r27c"
cd rustpotter-jni
cargo ndk -t arm64-v8a -o ../app/src/main/jniLibs build --release

# 2. APK
$env:JAVA_HOME = "C:\Program Files\Android\Android Studio\jbr"
cd ..
.\gradlew.bat :app:assembleDebug
# → app/build/outputs/apk/debug/app-debug.apk
```

Install via `adb install` (or copy the APK to the phone). On first run open
Settings in the app, enter the server URL and master key, and Test connection.

There is no bundled wake model — turning on "Hey Axon" for the first time
opens the in-app enrollment flow, which builds a personal `.rpw` model
on-device from a few recordings of your own voice.

## Layout

- `app/` — Kotlin app (`com.axon.androidcompanion`): `api/` HTTP+WS client, `audio/`
  recorder/player/chime, `wake/` JNI bridge + foreground service, `assist/`
  digital-assistant role services, `ui/` chat screen + settings.
- `rustpotter-jni/` — standalone Rust cdylib wrapping rustpotter 3.x for JNI.
  Deliberately outside the repo's root cargo workspace.
