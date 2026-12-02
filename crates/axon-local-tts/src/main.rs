//! On-device TTS HTTP service for the Axon dashboard.
//!
//! Runs the same sherpa-onnx engine the agent uses, but on the machine you
//! actually browse from. The dashboard probes `127.0.0.1:8765`, speaks through
//! it when present, and falls back to the server's Piper/cloud ladder when it
//! is not. Kokoro (`voices.bin`) and Piper/VITS (`model.onnx` + `tokens.txt`)
//! voice directories are both supported.
//!
//! ```text
//! axon-local-tts --model-dir ~/.local/share/axon-local-tts/model
//! ```
//!
//! Bind is loopback-only by default. `--allow-origin` controls the CORS origin
//! the dashboard is served from (`*` by default, which is fine for a service
//! only reachable on localhost).
//!
//! ## Standalone single-file build
//!
//! Built with `AXON_TTS_VOICE_TAR=<tar> cargo build --release` (see
//! `deploy/build-standalone-tts.sh`), the model directory is embedded in the
//! executable: run it anywhere with no flags and it unpacks the voice (once)
//! to the user's cache dir and speaks it — af_sarah by default. The deploy
//! build for the server stays slim (no embedded voice): its worker is spawned
//! with an explicit `--model-dir` pointing at the installed Piper voice.
//!
//! ## Worker mode (`--stdio`)
//!
//! The Axon server runs this same binary as a short-lived child process for its
//! own local Piper voice instead of linking sherpa-onnx into the agent: it
//! spawns `axon-local-tts --stdio --model-dir <voice>`, keeps it warm while a
//! reply is being spoken, and kills it after 10 quiet minutes. Process exit is
//! the only way to hand onnxruntime's memory back to the OS reliably — dropping
//! an in-process engine leaves the freed pages stranded in malloc arenas, so
//! the agent's RSS never came back down.
//!
//! Protocol: one JSON request per line on stdin (`{"text","sid","speed"}`);
//! each answer on stdout is the 4-byte magic `AXTS`, a status byte (0 = WAV,
//! 1 = UTF-8 error message), a little-endian u32 payload length, then the
//! payload. Logs go to stderr only. The worker exits on stdin EOF, so it can
//! never outlive the agent that spawned it.

use std::fs;
use std::io::{BufRead, Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use axum::extract::State;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bzip2::read::BzDecoder;
use serde::Deserialize;
use serde_json::{json, Value};
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsKokoroModelConfig,
    OfflineTtsModelConfig, OfflineTtsVitsModelConfig,
};
use tar::Archive;
use tower_http::cors::{Any, CorsLayer};

/// Same ceiling the server uses; a longer reply is truncated rather than
/// rejected, so the first sentence still gets spoken.
const MAX_TTS_CHARS: usize = 4000;

/// sherpa-onnx `tts-models` release, where both Kokoro and Piper voices are
/// published as `<name>.tar.bz2` / `vits-piper-<name>.tar.bz2`.
const VOICE_RELEASE_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models";

/// Download/extract caps for a dashboard voice install. A voice tarball is
/// ~60–100 MB compressed and well under this; the cap stops a redirect or a
/// corrupt archive from filling the disk.
const MAX_VOICE_DOWNLOAD: u64 = 256 * 1024 * 1024;
const MAX_VOICE_EXTRACTED: u64 = 512 * 1024 * 1024;

/// The speakers in kokoro-en-v0_19 (and kokoro-int8-en-v0_19), in sid order —
/// sherpa-onnx exposes only a count, so known names live here for the picker.
/// A different Kokoro model falls back to "Speaker N" labels.
const KOKORO_SPEAKERS: [(&str, &str); 11] = [
    ("af", "AF — American female"),
    ("af_bella", "Bella — American female"),
    ("af_nicole", "Nicole — American female"),
    ("af_sarah", "Sarah — American female"),
    ("af_sky", "Sky — American female"),
    ("am_adam", "Adam — American male"),
    ("am_michael", "Michael — American male"),
    ("bf_emma", "Emma — British female"),
    ("bf_isabella", "Isabella — British female"),
    ("bm_george", "George — British male"),
    ("bm_lewis", "Lewis — British male"),
];

/// A voice model tarred into the binary (see build.rs). Set `AXON_TTS_VOICE_TAR`
/// to a tar of a model directory when building to produce the standalone
/// single-file build; without it the binary is slim and needs `--model-dir`.
#[cfg(embedded_voice)]
static EMBEDDED_VOICE_TAR: &[u8] = include_bytes!(env!("AXON_TTS_EMBED_TAR"));
#[cfg(not(embedded_voice))]
static EMBEDDED_VOICE_TAR: &[u8] = &[];

/// af_sarah's speaker index in the embedded kokoro-en-v0_19 voices.bin
/// (0 af_heart, 1 af_bella, 2 af_nicole, 3 af_sarah — sherpa-onnx's fixed
/// speaker table). Used when the embedded voice runs and `--sid` wasn't given.
const EMBEDDED_KOKERO_DEFAULT_SID: i32 = 3;

/// Where the embedded voice is unpacked on first run: under the user's cache
/// dir, so a deleted model returns on the next start and never touches $HOME's
/// data areas.
fn embedded_voice_cache_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".cache")))
    }
    .unwrap_or_else(|_| PathBuf::from("."));
    base.join("axon-local-tts").join("embedded-voice")
}

/// Unpack `bytes` (an uncompressed tar whose entries are the model directory's
/// contents) into `dest` — atomically via a sibling temp dir, so a crash
/// mid-extract can never leave a half-written voice behind. Returns the dir to
/// load the model from.
fn extract_embedded_voice(bytes: &[u8], dest: &Path) -> Result<PathBuf> {
    if dest.join("tokens.txt").is_file() {
        return Ok(dest.to_path_buf()); // already extracted by an earlier run
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create cache directory {}", parent.display()))?;
    }
    let tmp = dest.with_extension("extracting");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)
        .with_context(|| format!("create temp directory {}", tmp.display()))?;
    let mut archive = tar::Archive::new(bytes);
    archive
        .unpack(&tmp)
        .with_context(|| format!("unpack the embedded voice into {}", tmp.display()))?;
    // A tar made with `tar -C <model-dir> -cf out.tar .` nests everything under
    // `./`; if the temp dir holds exactly one directory, move IT into place so
    // `dest` ends up with tokens.txt/model at its top level either way.
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&tmp)
        .with_context(|| format!("read {}", tmp.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    if entries.len() == 1 && entries[0].is_dir() {
        let inner = entries.remove(0);
        std::fs::rename(&inner, dest).with_context(|| {
            format!("move {} into place at {}", inner.display(), dest.display())
        })?;
        let _ = std::fs::remove_dir_all(&tmp);
    } else {
        std::fs::rename(&tmp, dest)
            .with_context(|| format!("move {} into place at {}", tmp.display(), dest.display()))?;
    }
    let _ = std::io::stderr().write_all(
        format!(
            "[local-tts] embedded voice extracted to {}\n",
            dest.display()
        )
        .as_bytes(),
    );
    Ok(dest.to_path_buf())
}

/// Pick the model directory: explicit `--model-dir`/env beats everything, then
/// the embedded voice, else an error telling the user what to do.
fn resolve_model_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if EMBEDDED_VOICE_TAR.is_empty() {
        bail!(
            "no voice: pass --model-dir, set AXON_LOCAL_TTS_MODEL_DIR, or rebuild with \
             AXON_TTS_VOICE_TAR set (see deploy/build-standalone-tts.sh) to embed one"
        )
    }
    let dest = embedded_voice_cache_dir();
    extract_embedded_voice(EMBEDDED_VOICE_TAR, &dest)
}

#[derive(Clone)]
struct AppState {
    engine: Arc<Mutex<Engine>>,
    /// The voice the service was started with (embedded or `--model-dir`).
    default_voice_dir: PathBuf,
    /// Directory scanned for additional installed voices.
    voices_dir: PathBuf,
}

struct Engine {
    model_dir: PathBuf,
    kind: ModelKind,
    threads: i32,
    vits: VitsKnobs,
    default_sid: i32,
    default_speed: f32,
    silence_scale: f32,
    idle_unload: Duration,
    last_used: Instant,
    tts: Option<OfflineTts>,
    speakers: i32,
    sample_rate: i32,
}

/// Piper/VITS engine-build knobs (ignored for Kokoro). `None` keeps the
/// engine's own default (0.667 / 0.8).
#[derive(Clone, Copy, Debug, Default)]
struct VitsKnobs {
    noise_scale: Option<f32>,
    noise_w: Option<f32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModelKind {
    Kokoro,
    Vits,
}

impl ModelKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Kokoro => "kokoro",
            Self::Vits => "vits",
        }
    }
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    fn load(
        model_dir: PathBuf,
        threads: i32,
        vits: VitsKnobs,
        default_sid: i32,
        default_speed: f32,
        silence_scale: f32,
        idle_unload: Duration,
    ) -> Result<Self> {
        let kind = detect_kind(&model_dir)?;
        let tts = build_tts(&model_dir, kind, threads, vits)?;
        Ok(Self {
            model_dir,
            kind,
            threads,
            vits,
            default_sid,
            default_speed,
            silence_scale,
            idle_unload,
            last_used: Instant::now(),
            speakers: tts.num_speakers(),
            sample_rate: tts.sample_rate(),
            tts: Some(tts),
        })
    }

    fn ensure_loaded(&mut self) -> Result<()> {
        let expired = self.idle_unload > Duration::ZERO
            && self.tts.is_some()
            && self.last_used.elapsed() >= self.idle_unload;
        if expired {
            self.tts = None;
            eprintln!("[local-tts] idle: engine unloaded");
        }
        if self.tts.is_none() {
            eprintln!(
                "[local-tts] loading {} voice from {}",
                self.kind.as_str(),
                self.model_dir.display()
            );
            let tts = build_tts(&self.model_dir, self.kind, self.threads, self.vits)?;
            self.speakers = tts.num_speakers();
            self.sample_rate = tts.sample_rate();
            self.tts = Some(tts);
        }
        Ok(())
    }

    fn speak(&mut self, text: &str, sid: Option<i32>, speed: Option<f32>) -> Result<Vec<u8>> {
        self.ensure_loaded()?;
        let wav = {
            let tts = self.tts.as_ref().expect("engine loaded above");
            let cfg = GenerationConfig {
                sid: sid.unwrap_or(self.default_sid),
                speed: speed.unwrap_or(self.default_speed),
                silence_scale: self.silence_scale,
                ..Default::default()
            };
            let audio = tts
                .generate_with_config(text, &cfg, None::<fn(&[f32], f32) -> bool>)
                .context("sherpa-onnx returned no audio")?;
            wav_from_f32(audio.samples(), audio.sample_rate().max(1) as u32)
        };
        self.last_used = Instant::now();
        Ok(wav)
    }
}

impl Engine {
    /// Switch to another installed voice. The model is loaded lazily by the
    /// next `ensure_loaded`, so switching is a directory change plus a drop.
    fn use_voice(&mut self, dir: PathBuf) -> Result<()> {
        if self.model_dir == dir {
            return Ok(());
        }
        let kind = detect_kind(&dir)?;
        self.model_dir = dir;
        self.kind = kind;
        self.tts = None;
        self.default_sid = 0;
        self.last_used = Instant::now();
        Ok(())
    }
}

impl AppState {
    /// Resolve the optional request `voice` to a model directory. An empty or
    /// `"default"` value keeps the voice the service started with.
    fn voice_dir(&self, voice: Option<&str>) -> Result<PathBuf> {
        let Some(voice) = voice.map(str::trim).filter(|v| !v.is_empty() && *v != "default")
        else {
            return Ok(self.default_voice_dir.clone());
        };
        if !valid_voice_id(voice) {
            bail!("invalid voice id '{voice}'");
        }
        let dir = self.voices_dir.join(voice);
        detect_kind(&dir).with_context(|| format!("voice '{voice}' is not installed"))?;
        Ok(dir)
    }

    fn speak(
        &self,
        text: &str,
        voice: Option<&str>,
        sid: Option<i32>,
        speed: Option<f32>,
    ) -> Result<Vec<u8>> {
        let dir = self.voice_dir(voice)?;
        let mut engine = self
            .engine
            .lock()
            .map_err(|_| anyhow::anyhow!("engine lock poisoned"))?;
        engine.use_voice(dir)?;
        engine.speak(text, sid, speed)
    }
}

#[derive(Deserialize)]
struct SpeakRequest {
    text: String,
    /// Installed voice/model directory id. Empty/"default" = the startup voice.
    voice: Option<String>,
    sid: Option<i32>,
    speed: Option<f32>,
}

#[derive(Deserialize)]
struct InstallVoiceRequest {
    voice: String,
}

/// Voice ids are directory names from the sherpa-onnx catalogue. Reject path
/// tricks here because both the scan and the install join them onto a root.
fn valid_voice_id(id: &str) -> bool {
    let id = id.trim();
    !id.is_empty()
        && id.len() <= 96
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Release URL for a catalogue id: Kokoro ids are already full tarball names
/// (`kokoro-int8-en-v0_19`), Piper ids need the `vits-piper-` prefix.
fn voice_tar_url(id: &str) -> Result<String> {
    if !valid_voice_id(id) {
        bail!("invalid voice id '{id}'");
    }
    if id.starts_with("kokoro") {
        Ok(format!("{VOICE_RELEASE_URL}/{id}.tar.bz2"))
    } else {
        Ok(format!("{VOICE_RELEASE_URL}/vits-piper-{id}.tar.bz2"))
    }
}

/// Download and extract one voice tarball into `voices_dir/<id>`. The archive
/// is unpacked into a temp directory first, so a failed download never leaves
/// a half-voice the scanner would treat as installed.
fn install_voice(id: &str, voices_dir: &Path) -> Result<PathBuf> {
    let id = id.trim();
    let final_dir = voices_dir.join(id);
    if detect_kind(&final_dir).is_ok() {
        return Ok(final_dir);
    }
    fs::create_dir_all(voices_dir)
        .with_context(|| format!("create voices directory {}", voices_dir.display()))?;

    let stamp = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let work = voices_dir.join(format!(".install-{id}-{stamp}"));
    let tar_path = work.with_extension("tar.bz2");
    let extract_dir = work.with_extension("extract");
    let _ = fs::remove_dir_all(&work);
    let _ = fs::remove_file(&tar_path);
    let _ = fs::remove_dir_all(&extract_dir);
    let result = (|| -> Result<PathBuf> {
        fs::create_dir_all(&work)?;
        let url = voice_tar_url(id)?;
        eprintln!("[local-tts] installing voice '{id}' from {url}");
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(600))
            .build();
        let resp = agent
            .get(&url)
            .call()
            .with_context(|| format!("download {url}"))?;
        let mut reader = resp.into_reader().take(MAX_VOICE_DOWNLOAD);
        let mut file = fs::File::create(&tar_path)?;
        let copied = std::io::copy(&mut reader, &mut file)?;
        if copied >= MAX_VOICE_DOWNLOAD {
            bail!("voice download exceeded {} MB", MAX_VOICE_DOWNLOAD / 1024 / 1024);
        }
        drop(file);

        fs::create_dir_all(&extract_dir)?;
        let decoder = BzDecoder::new(fs::File::open(&tar_path)?);
        let mut archive = Archive::new(decoder);
        let mut unpacked = 0u64;
        for entry in archive.entries().context("read voice archive")? {
            let mut entry = entry.context("read voice archive entry")?;
            unpacked = unpacked.saturating_add(entry.size());
            if unpacked > MAX_VOICE_EXTRACTED {
                bail!(
                    "voice archive expands beyond {} MB",
                    MAX_VOICE_EXTRACTED / 1024 / 1024
                );
            }
            // `unpack_in` returns false when an entry would land outside the
            // target (path traversal); never keep going after that.
            if !entry.unpack_in(&extract_dir).context("extract voice archive")? {
                bail!("voice archive contains a path outside the voices directory");
            }
        }

        // sherpa-onnx tarballs hold one top-level `vits-piper-*` / `kokoro-*`
        // directory; hoist it so `<voices_dir>/<id>` is the voice itself.
        let mut entries: Vec<PathBuf> = fs::read_dir(&extract_dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        let src = if entries.len() == 1 && entries[0].is_dir() {
            entries.remove(0)
        } else {
            extract_dir.clone()
        };
        detect_kind(&src).context("downloaded archive is not a TTS voice")?;
        if final_dir.exists() {
            fs::remove_dir_all(&final_dir)?;
        }
        fs::rename(&src, &final_dir)
            .with_context(|| format!("move voice into {}", final_dir.display()))?;
        Ok(final_dir)
    })();
    let _ = fs::remove_dir_all(&work);
    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_file(&tar_path);
    let dir = result?;
    eprintln!("[local-tts] installed voice '{}' at {}", id, dir.display());
    Ok(dir)
}

/// Speaker list for a voice. Known Kokoro names beat a bare index; VITS voices
/// are single-speaker. The loaded engine's real count wins when it is current.
fn speakers_for(dir: &Path, current: Option<i32>) -> Vec<Value> {
    match detect_kind(dir) {
        Ok(ModelKind::Kokoro) => {
            let count = current.unwrap_or(KOKORO_SPEAKERS.len() as i32).max(0);
            (0..count)
                .map(|sid| {
                    let (name, label) = KOKORO_SPEAKERS
                        .get(sid as usize)
                        .copied()
                        .unwrap_or(("speaker", "Speaker"));
                    json!({"id": sid, "name": name, "label": label})
                })
                .collect()
        }
        _ => vec![json!({"id": 0, "name": "default", "label": "Default voice"})],
    }
}

/// Installed voice descriptions, the startup voice first (id `default`), then
/// every complete model directory under `voices_dir`. A startup voice living
/// inside `voices_dir` is listed once, by directory name.
fn voice_list(
    default_dir: &Path,
    voices_dir: &Path,
    current_dir: Option<&Path>,
    current_speakers: Option<i32>,
) -> Vec<Value> {
    let mut voices = Vec::new();
    let default_canon = default_dir.canonicalize().ok();
    let default_inside = default_canon.as_ref().is_some_and(|d| {
        voices_dir
            .canonicalize()
            .map(|v| d.starts_with(v))
            .unwrap_or(false)
    });
    let is_current = |dir: &Path| current_dir.map(|c| c == dir).unwrap_or(false);
    if !default_inside {
        let label = default_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| format!("Built-in — {n}"))
            .unwrap_or_else(|| "Built-in voice".to_string());
        voices.push(json!({
            "id": "default",
            "label": label,
            "kind": detect_kind(default_dir).map(|k| k.as_str()).unwrap_or("unknown"),
            "speakers": speakers_for(
                default_dir,
                is_current(default_dir).then_some(current_speakers).flatten(),
            ),
        }));
    }
    if let Ok(entries) = fs::read_dir(voices_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir() && detect_kind(p).is_ok())
            .collect();
        dirs.sort();
        for dir in dirs {
            let Some(id) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            voices.push(json!({
                "id": id,
                "label": id,
                "kind": detect_kind(&dir).map(|k| k.as_str()).unwrap_or("unknown"),
                "speakers": speakers_for(
                    &dir,
                    is_current(&dir).then_some(current_speakers).flatten(),
                ),
            }));
        }
    }
    voices
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

async fn health(State(state): State<AppState>) -> Response {
    // try_lock, never lock: a synthesis holds the engine mutex for seconds, and
    // the dashboard's probe gives up after 800 ms. Waiting here made the probe
    // fail mid-reply, which marked this engine "down" and pushed every
    // following sentence onto the server — loading the server's own engine.
    // (A blocking lock inside an async handler also parked a runtime worker.)
    let engine = match state.engine.try_lock() {
        Ok(engine) => engine,
        Err(TryLockError::WouldBlock) => {
            return Json(json!({ "ok": true, "busy": true, "loaded": true })).into_response()
        }
        Err(TryLockError::Poisoned(_)) => {
            return ApiError::internal("engine lock poisoned").into_response()
        }
    };
    Json(json!({
        "ok": true,
        "engine": engine.kind.as_str(),
        "model_dir": engine.model_dir.display().to_string(),
        "speakers": engine.speakers,
        "sid": engine.default_sid,
        "speed": engine.default_speed,
        "sample_rate": engine.sample_rate,
        "loaded": engine.tts.is_some(),
    }))
    .into_response()
}

/// Installed voices and their speakers, for the dashboard's pickers. A busy
/// engine still answers — the list does not depend on the model being loaded;
/// only the "current" marker and exact speaker count do.
async fn voices(State(state): State<AppState>) -> Response {
    let (current_dir, current_speakers, sid, speed) = match state.engine.try_lock() {
        Ok(engine) => (
            Some(engine.model_dir.clone()),
            Some(engine.speakers),
            Some(engine.default_sid),
            Some(engine.default_speed),
        ),
        _ => (None, None, None, None),
    };
    let list = voice_list(
        &state.default_voice_dir,
        &state.voices_dir,
        current_dir.as_deref(),
        current_speakers,
    );
    // `voice_list` lists a startup voice that lives inside voices_dir under its
    // own directory name, so report that name as "current" rather than the
    // synthetic "default" id the list does not contain.
    let default_inside = state
        .default_voice_dir
        .canonicalize()
        .ok()
        .zip(state.voices_dir.canonicalize().ok())
        .is_some_and(|(d, v)| d.starts_with(v));
    Json(json!({
        "ok": true,
        "voices": list,
        "current": current_dir.as_ref().and_then(|d| {
            if d == &state.default_voice_dir && !default_inside {
                Some("default".to_string())
            } else {
                d.file_name().and_then(|n| n.to_str()).map(str::to_string)
            }
        }),
        "sid": sid,
        "speed": speed,
        "voices_dir": state.voices_dir.display().to_string(),
    }))
    .into_response()
}

/// Download and install a catalogue voice. Runs the network/extract work on the
/// blocking pool so a 100 MB download never stalls the HTTP runtime.
async fn install_voice_handler(
    State(state): State<AppState>,
    Json(req): Json<InstallVoiceRequest>,
) -> Result<Json<Value>, ApiError> {
    let id = req.voice.trim().to_string();
    if !valid_voice_id(&id) {
        return Err(ApiError::bad("voice id may only contain letters, digits, '.', '_' and '-'"));
    }
    let dir = state.voices_dir.clone();
    let installed = tokio::task::spawn_blocking(move || install_voice(&id, &dir))
        .await
        .map_err(|e| ApiError::internal(format!("install task failed: {e}")))?
        .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    Ok(Json(json!({
        "ok": true,
        "voice": installed.file_name().and_then(|n| n.to_str()),
        "path": installed.display().to_string(),
    })))
}

async fn speak(
    State(state): State<AppState>,
    Json(req): Json<SpeakRequest>,
) -> Result<Response, ApiError> {
    let text: String = req.text.trim().chars().take(MAX_TTS_CHARS).collect();
    if text.is_empty() {
        return Err(ApiError::bad("no text to speak"));
    }
    let sid = req.sid;
    let speed = req.speed.filter(|s| *s > 0.0);
    let voice = req.voice;
    let wav = tokio::task::spawn_blocking(move || state.speak(&text, voice.as_deref(), sid, speed))
        .await
        .map_err(|e| ApiError::internal(format!("synthesis task failed: {e}")))?
        .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    Ok((
        [
            (header::CONTENT_TYPE, "audio/wav"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        wav,
    )
        .into_response())
}

#[derive(Clone)]
struct Args {
    model_dir: PathBuf,
    /// `--model-dir` (or its env default) was given explicitly — then the
    /// embedded voice, if any, stays unused.
    model_dir_explicit: bool,
    /// Directory scanned for extra installed voices (`--voices-dir`, default
    /// the per-user axon-local-tts models dir). The startup voice stays usable
    /// even when this directory does not exist yet.
    voices_dir: Option<PathBuf>,
    /// Maintenance mode: download one catalogue voice and exit, no service.
    install_voice: Option<String>,
    host: String,
    port: u16,
    threads: i32,
    vits: VitsKnobs,
    stdio: bool,
    sid: i32,
    /// `--sid` was given explicitly — then it always wins over the embedded
    /// voice's af_sarah default.
    sid_explicit: bool,
    speed: f32,
    silence_scale: f32,
    idle_unload: Duration,
    allow_origin: String,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            model_dir: default_model_dir(),
            model_dir_explicit: false,
            voices_dir: None,
            install_voice: None,
            host: "127.0.0.1".to_string(),
            port: 8765,
            threads: 2,
            vits: VitsKnobs::default(),
            stdio: false,
            sid: 0,
            sid_explicit: false,
            speed: 1.0,
            silence_scale: 1.0,
            idle_unload: Duration::ZERO,
            allow_origin: "*".to_string(),
        }
    }
}

fn parse_args() -> Result<Args> {
    let mut args = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--model-dir" => {
                args.model_dir = PathBuf::from(next_value(&mut it, &flag)?);
                args.model_dir_explicit = true;
            }
            "--voices-dir" => {
                args.voices_dir = Some(PathBuf::from(next_value(&mut it, &flag)?));
            }
            "--install-voice" => {
                args.install_voice = Some(next_value(&mut it, &flag)?);
            }
            "--host" => args.host = next_value(&mut it, &flag)?,
            "--port" => {
                args.port = next_value(&mut it, &flag)?
                    .parse()
                    .context("--port must be a number")?
            }
            "--threads" => {
                args.threads = next_value(&mut it, &flag)?
                    .parse()
                    .context("--threads must be a number")?
            }
            "--sid" => {
                args.sid = next_value(&mut it, &flag)?
                    .parse()
                    .context("--sid must be a number")?;
                args.sid_explicit = true;
            }
            "--speed" => {
                args.speed = next_value(&mut it, &flag)?
                    .parse()
                    .context("--speed must be a number")?
            }
            "--silence-scale" => {
                args.silence_scale = next_value(&mut it, &flag)?
                    .parse()
                    .context("--silence-scale must be a number")?
            }
            "--idle-unload" => {
                let secs: u64 = next_value(&mut it, &flag)?
                    .parse()
                    .context("--idle-unload must be a number of seconds")?;
                args.idle_unload = Duration::from_secs(secs);
            }
            "--allow-origin" => args.allow_origin = next_value(&mut it, &flag)?,
            "--noise-scale" => {
                args.vits.noise_scale = Some(
                    next_value(&mut it, &flag)?
                        .parse()
                        .context("--noise-scale must be a number")?,
                )
            }
            "--noise-w" => {
                args.vits.noise_w = Some(
                    next_value(&mut it, &flag)?
                        .parse()
                        .context("--noise-w must be a number")?,
                )
            }
            "--stdio" => args.stdio = true,
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}; try --help"),
        }
    }
    if args.threads < 1 {
        bail!("--threads must be at least 1");
    }
    if args.sid < 0 {
        bail!("--sid must be zero or greater");
    }
    if args.speed <= 0.0 {
        bail!("--speed must be greater than zero");
    }
    Ok(args)
}

fn next_value(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    it.next().with_context(|| format!("{flag} needs a value"))
}

fn print_help() {
    println!(
        "axon-local-tts — optional on-device TTS for the Axon dashboard\n\
         \n\
         Usage: axon-local-tts [options]\n\
         \n\
         Options:\n\
           --model-dir DIR       Voice directory (default: {}; omitted or blank\n\
                                 = the embedded voice when the binary was built\n\
                                 with one, af_sarah by default)\n\
           --voices-dir DIR      Extra installed voices scanned by /voices\n\
                                 (default: {}; dashboard can install into it)\n\
           --install-voice ID    Download a catalogue voice into --voices-dir and\n\
                                 exit (e.g. en_US-amy-medium or kokoro-int8-en-v0_19)\n\
           --host ADDR           Bind address (default: 127.0.0.1)\n\
           --port PORT           Port (default: 8765)\n\
           --threads N           Synthesis threads (default: 2)\n\
           --sid N               Default speaker id (default: 0; 3 = af_sarah\n\
                                 for the embedded Kokoro voice)\n\
           --speed F             Default speaking speed (default: 1.0)\n\
           --silence-scale F     Pause scale (default: 1.0)\n\
           --idle-unload SECS    Drop the model after SECS idle (default: 0 = never)\n\
           --allow-origin ORIGIN CORS origin (default: *; set to your dashboard URL)\n\
           --noise-scale F       Piper/VITS expressiveness (default: 0.667)\n\
           --noise-w F           Piper/VITS cadence variability (default: 0.8)\n\
           --stdio               Worker mode for the Axon server: requests on stdin,\n\
                                 framed WAV on stdout, exit on stdin EOF (no HTTP)\n\
           -h, --help            Show this help\n\
         \n\
         The directory must contain a Kokoro model (model.onnx + voices.bin +\n\
         tokens.txt + espeak-ng-data/) or a Piper/VITS model (model.onnx +\n\
         tokens.txt + espeak-ng-data/).",
        default_model_dir().display(),
        default_voices_dir().display()
    );
}

fn default_model_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("AXON_LOCAL_TTS_MODEL_DIR") {
        return PathBuf::from(dir);
    }
    data_base().join("axon-local-tts").join("model")
}

/// Where dashboard-installed extra voices live. The install script uses the
/// same root, so voices it downloads appear in the picker without re-running it.
fn default_voices_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("AXON_LOCAL_TTS_VOICES_DIR") {
        return PathBuf::from(dir);
    }
    data_base().join("axon-local-tts").join("models")
}

fn data_base() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    };
    base.unwrap_or_else(|_| PathBuf::from("."))
}

fn detect_kind(dir: &Path) -> Result<ModelKind> {
    if dir.join("voices.bin").is_file() && dir.join("tokens.txt").is_file() {
        return Ok(ModelKind::Kokoro);
    }
    if find_onnx(dir).is_some() && dir.join("tokens.txt").is_file() {
        return Ok(ModelKind::Vits);
    }
    bail!(
        "no TTS model found in {} — expected a Kokoro (model.onnx + voices.bin + tokens.txt) \
         or Piper/VITS (model.onnx + tokens.txt) voice directory",
        dir.display()
    )
}

fn find_onnx(dir: &Path) -> Option<PathBuf> {
    let preferred = dir.join("model.onnx");
    if preferred.is_file() {
        return Some(preferred);
    }
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("onnx"))
}

fn build_tts(dir: &Path, kind: ModelKind, threads: i32, knobs: VitsKnobs) -> Result<OfflineTts> {
    let onnx =
        find_onnx(dir).with_context(|| format!("no .onnx model found in {}", dir.display()))?;
    let tokens = dir.join("tokens.txt");
    let data_dir = dir.join("espeak-ng-data");
    let lexicon = dir.join("lexicon.txt");
    let data_dir = data_dir.is_dir().then(|| data_dir.display().to_string());
    let lexicon = lexicon.is_file().then(|| lexicon.display().to_string());

    let mut model = OfflineTtsModelConfig {
        num_threads: threads,
        debug: false,
        provider: Some("cpu".to_string()),
        ..Default::default()
    };
    match kind {
        ModelKind::Kokoro => {
            model.kokoro = OfflineTtsKokoroModelConfig {
                model: Some(onnx.display().to_string()),
                voices: Some(dir.join("voices.bin").display().to_string()),
                tokens: Some(tokens.display().to_string()),
                data_dir,
                lexicon,
                ..Default::default()
            };
        }
        ModelKind::Vits => {
            model.vits = OfflineTtsVitsModelConfig {
                model: Some(onnx.display().to_string()),
                tokens: Some(tokens.display().to_string()),
                data_dir,
                lexicon,
                noise_scale: knobs.noise_scale.unwrap_or(0.667),
                noise_scale_w: knobs.noise_w.unwrap_or(0.8),
                ..Default::default()
            };
        }
    }

    OfflineTts::create(&OfflineTtsConfig {
        model,
        max_num_sentences: 1,
        ..Default::default()
    })
    .with_context(|| {
        format!(
            "sherpa-onnx could not load the {} voice in {}",
            kind.as_str(),
            dir.display()
        )
    })
}

/// f32 [-1, 1] samples -> canonical 16-bit mono WAV. Peak-normalized to about
/// -0.3 dBFS: Kokoro peaks around -10 dB, so without this its replies play far
/// quieter than Piper's and the device's volume ceiling is wasted. The gain is
/// capped so near-silence is not amplified into noise; a source already at or
/// above the target is only attenuated enough to avoid clipping.
fn wav_from_f32(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    const TARGET_PEAK: f32 = 0.97;
    const MAX_GAIN: f32 = 8.0;
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let gain = if peak > 0.01 {
        (TARGET_PEAK / peak).min(MAX_GAIN)
    } else {
        1.0
    };
    let data_len = (samples.len() * 2) as u32;
    let byte_rate = sample_rate * 2;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        let s = (sample * gain).clamp(-1.0, 1.0);
        let v = (s * 32767.0) as i16;
        wav.extend_from_slice(&v.to_le_bytes());
    }
    wav
}

/// Magic prefix of every `--stdio` response frame. Lets the parent detect a
/// stray write to stdout (from a native library) as corruption instead of
/// misreading it as a length.
const FRAME_MAGIC: &[u8; 4] = b"AXTS";

fn write_frame(out: &mut impl Write, ok: bool, payload: &[u8]) -> std::io::Result<()> {
    out.write_all(FRAME_MAGIC)?;
    out.write_all(&[if ok { 0 } else { 1 }])?;
    out.write_all(&(payload.len() as u32).to_le_bytes())?;
    out.write_all(payload)?;
    out.flush()
}

/// `--stdio` worker loop: one JSON request per stdin line, one frame per
/// answer. Returns (exiting the process, freeing every byte the engine held)
/// when stdin closes — i.e. when the agent drops or kills its handle.
fn run_stdio(mut engine: Engine) -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line.context("read request from stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        let result = serde_json::from_str::<SpeakRequest>(&line)
            .map_err(anyhow::Error::from)
            .and_then(|req| {
                let text: String = req.text.trim().chars().take(MAX_TTS_CHARS).collect();
                if text.is_empty() {
                    bail!("no text to speak");
                }
                engine.speak(&text, req.sid, req.speed.filter(|s| *s > 0.0))
            });
        match result {
            Ok(wav) => write_frame(&mut out, true, &wav),
            Err(e) => write_frame(&mut out, false, format!("{e:#}").as_bytes()),
        }
        .context("write response to stdout")?;
    }
    eprintln!("[local-tts] stdin closed: worker exiting");
    Ok(())
}

fn main() -> Result<()> {
    let mut args = parse_args()?;
    let voices_dir = args.voices_dir.clone().unwrap_or_else(default_voices_dir);
    if let Some(id) = args.install_voice.clone() {
        let dir = install_voice(&id, &voices_dir)?;
        println!("{}", dir.display());
        return Ok(());
    }
    // Embedded voice: used only when no model dir was asked for. Its default
    // speaker is af_sarah unless `--sid` said otherwise.
    args.model_dir = resolve_model_dir(args.model_dir_explicit.then_some(args.model_dir.as_path()))?;
    if !args.model_dir_explicit && !args.sid_explicit {
        args.sid = EMBEDDED_KOKERO_DEFAULT_SID;
    }
    eprintln!("[local-tts] loading {} ...", args.model_dir.display());
    let engine = Engine::load(
        args.model_dir.clone(),
        args.threads,
        args.vits,
        args.sid,
        args.speed,
        args.silence_scale,
        args.idle_unload,
    )?;
    eprintln!(
        "[local-tts] ready: {} voice, {} speakers, {} Hz",
        engine.kind.as_str(),
        engine.speakers,
        engine.sample_rate
    );

    if args.stdio {
        // No async runtime in worker mode: one blocking loop, no idle worker
        // threads, smallest possible footprint on the agent's server.
        return run_stdio(engine);
    }

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("start async runtime")?
        .block_on(serve(args, engine, voices_dir))
}

async fn serve(args: Args, engine: Engine, voices_dir: PathBuf) -> Result<()> {
    let state = AppState {
        engine: Arc::new(Mutex::new(engine)),
        default_voice_dir: args.model_dir.clone(),
        voices_dir,
    };

    let cors = CorsLayer::new()
        .allow_methods([Method::GET, Method::POST])
        .allow_headers([header::CONTENT_TYPE])
        // Chrome asks for this on public-HTTPS → loopback requests; without it
        // the dashboard's probe can be blocked even though the service is up.
        .allow_private_network(true);
    let cors = if args.allow_origin == "*" {
        cors.allow_origin(Any)
    } else {
        let origin: HeaderValue = args
            .allow_origin
            .parse()
            .context("--allow-origin must be a valid origin")?;
        cors.allow_origin(origin)
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/voices", get(voices))
        .route("/voices/install", post(install_voice_handler))
        .route("/speak", post(speak))
        .layer(cors)
        .with_state(state);

    let addr: SocketAddr = format!("{}:{}", args.host, args.port)
        .parse()
        .context("invalid --host/--port")?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    eprintln!("[local-tts] listening on http://{addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context("serve")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "axon-local-tts-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn wav_header_is_canonical_16_bit_mono() {
        let wav = wav_from_f32(&[0.0, 1.0, -1.0], 24000);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24000);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(wav.len(), 44 + 3 * 2);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
    }

    #[test]
    fn wav_peak_normalizes_quiet_audio_without_touching_silence() {
        let sample = |wav: &[u8], i: usize| {
            i16::from_le_bytes(wav[44 + i * 2..46 + i * 2].try_into().unwrap())
        };
        // Peak 0.5 → gain 1.94: the loudest sample reaches the target, the
        // quieter one scales with it, and true silence stays silent.
        let wav = wav_from_f32(&[0.25, -0.5, 0.0], 24000);
        assert!((sample(&wav, 0) - 15892).abs() <= 1);
        assert!((sample(&wav, 1) + 31784).abs() <= 1);
        assert_eq!(sample(&wav, 2), 0);

        let silent = wav_from_f32(&[0.0, 0.0], 24000);
        assert_eq!(sample(&silent, 0), 0);
        assert_eq!(sample(&silent, 1), 0);
    }

    #[test]
    fn embedded_voice_tar_extracts_once_and_hoists_root_dir() {
        use tar::Builder;
        // Build a tar like deploy/build-standalone-tts.sh does: contents under
        // a single `voice/` root (plus the plain `.`-style layout the hoist
        // handles), with the one file detect_kind keys on.
        let src = temp_dir("embed-src");
        std::fs::create_dir_all(src.join("voice/espeak-ng-data")).unwrap();
        std::fs::write(src.join("voice/tokens.txt"), b"a b c\n").unwrap();
        std::fs::write(src.join("voice/model.onnx"), b"onnx").unwrap();
        std::fs::write(src.join("voice/espeak-ng-data/dict"), b"x").unwrap();
        let mut tar = Vec::new();
        {
            let mut b = Builder::new(&mut tar);
            b.append_dir_all("voice", src.join("voice")).unwrap();
            b.finish().unwrap();
        }
        let dest = temp_dir("embed-dest").join("embedded-voice");
        let dir = extract_embedded_voice(&tar, &dest).unwrap();
        assert_eq!(dir, dest);
        assert!(dest.join("tokens.txt").is_file());
        assert!(dest.join("model.onnx").is_file());
        assert!(dest.join("espeak-ng-data/dict").is_file());
        // Second call with the same bytes: no re-extract, dir reused as-is.
        std::fs::write(dest.join("tokens.txt"), b"edited\n").unwrap();
        let again = extract_embedded_voice(&tar, &dest).unwrap();
        assert_eq!(again, dest);
        assert_eq!(
            std::fs::read(dest.join("tokens.txt")).unwrap(),
            b"edited\n",
            "second call must not overwrite an already-extracted voice"
        );
    }

    #[test]
    fn stdio_frame_layout() {
        let mut buf = Vec::new();
        write_frame(&mut buf, true, b"RIFFdata").unwrap();
        assert_eq!(&buf[..4], b"AXTS");
        assert_eq!(buf[4], 0);
        assert_eq!(u32::from_le_bytes(buf[5..9].try_into().unwrap()), 8);
        assert_eq!(&buf[9..], b"RIFFdata");

        let mut err = Vec::new();
        write_frame(&mut err, false, b"boom").unwrap();
        assert_eq!(err[4], 1);
        assert_eq!(&err[9..], b"boom");
    }

    #[test]
    fn detects_kokoro_and_vits_voice_layouts() {
        let kokoro = temp_dir("kokoro");
        std::fs::write(kokoro.join("model.onnx"), b"fake").unwrap();
        std::fs::write(kokoro.join("voices.bin"), b"fake").unwrap();
        std::fs::write(kokoro.join("tokens.txt"), b"fake").unwrap();
        assert_eq!(detect_kind(&kokoro).unwrap(), ModelKind::Kokoro);

        let vits = temp_dir("vits");
        std::fs::write(vits.join("model.onnx"), b"fake").unwrap();
        std::fs::write(vits.join("tokens.txt"), b"fake").unwrap();
        assert_eq!(detect_kind(&vits).unwrap(), ModelKind::Vits);

        let empty = temp_dir("empty");
        assert!(detect_kind(&empty).is_err());

        std::fs::remove_dir_all(kokoro).ok();
        std::fs::remove_dir_all(vits).ok();
        std::fs::remove_dir_all(empty).ok();
    }

    #[test]
    fn voice_ids_and_release_urls_are_strict() {
        assert!(valid_voice_id("en_US-amy-medium"));
        assert!(valid_voice_id("kokoro-int8-en-v0_19"));
        for bad in ["", "../x", "a/b", "a\\b", ".hidden", "a b", "a;rm"] {
            assert!(!valid_voice_id(bad), "{bad:?} must be rejected");
        }
        assert_eq!(
            voice_tar_url("en_US-amy-medium").unwrap(),
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-piper-en_US-amy-medium.tar.bz2"
        );
        assert_eq!(
            voice_tar_url("kokoro-int8-en-v0_19").unwrap(),
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/kokoro-int8-en-v0_19.tar.bz2"
        );
        assert!(voice_tar_url("../x").is_err());
    }

    #[test]
    fn voice_list_marks_complete_dirs_and_kokoro_speakers() {
        let root = temp_dir("voices-root");
        let default = temp_dir("voices-default");
        std::fs::write(default.join("model.onnx"), b"fake").unwrap();
        std::fs::write(default.join("voices.bin"), b"fake").unwrap();
        std::fs::write(default.join("tokens.txt"), b"fake").unwrap();

        let installed = root.join("en_US-amy-medium");
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join("model.onnx"), b"fake").unwrap();
        std::fs::write(installed.join("tokens.txt"), b"fake").unwrap();
        // A partial dir must not be offered.
        std::fs::create_dir_all(root.join("half")).unwrap();
        std::fs::write(root.join("half/model.onnx"), b"fake").unwrap();

        let list = voice_list(&default, &root, Some(&installed), Some(1));
        let ids: Vec<&str> = list
            .iter()
            .filter_map(|v| v.get("id").and_then(|id| id.as_str()))
            .collect();
        assert_eq!(ids, vec!["default", "en_US-amy-medium"]);

        let builtin_speakers = list[0]["speakers"].as_array().unwrap();
        assert_eq!(builtin_speakers.len(), KOKORO_SPEAKERS.len());
        assert_eq!(builtin_speakers[3]["name"], "af_sarah");
        let vits_speakers = list[1]["speakers"].as_array().unwrap();
        assert_eq!(vits_speakers.len(), 1);

        std::fs::remove_dir_all(root).ok();
        std::fs::remove_dir_all(default).ok();
    }
}
