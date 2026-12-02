//! Dashboard voice endpoints.
//!
//! * `POST /api/audio/transcribe` — takes a recorded clip (multipart `file`
//!   field, as produced by the browser's MediaRecorder) and returns
//!   `{ok, text}` from the configured OpenAI-compatible `/audio/transcriptions`
//!   endpoint. The actual client lives in `crate::stt`, shared with the
//!   messaging gateways' voice-message handling.
//! * `POST /api/audio/speech` — spoken agent replies: `{text}` in, synthesized
//!   audio out via `crate::tts` (streamed through from OpenAI-compatible
//!   `/audio/speech` hosts; buffered WAV from Gemini's native speech API).
//!   Any non-2xx here means "no TTS" — the Chat page falls back to browser
//!   speech synthesis.
//! * `POST /api/audio/models` — the `stt.model`/`tts.model` dropdown feed:
//!   audio models available at a given base URL (`{kind: "stt"|"tts"}`).
//!   Served from the `provider_model_cache` (daily prefetch sweep) with a
//!   live-fetch fallback, mirroring `/api/models/available` for chat models.
//! * `POST /api/audio/piper/install` — install a server-side Piper voice by
//!   catalogue id, then return the refreshed installed-voice list.

use super::*;
use axum::body::Body;
use axum::extract::Multipart;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

pub async fn transcribe_audio(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Json<Value> {
    // Same gate as before the pool existed, widened: voice input is configured
    // when either a `role = "stt"` pool model or the `stt.*` settings exist.
    if !crate::stt::configured(&state.settings, &state.router).await {
        return Json(json!({
            "error": "Speech-to-text is not configured — add a model with role \"stt\" on the Models page (e.g. Groq whisper-large-v3-turbo), or set stt.base_url and stt.model under Settings → Voice Input (e.g. Groq: https://api.groq.com/openai/v1 + whisper-large-v3-turbo)."
        }));
    }

    // First non-empty field is the clip; the browser sends exactly one.
    let mut audio: Option<(Vec<u8>, String, String)> = None;
    while let Ok(Some(field)) = multipart.next_field().await {
        let filename = field.file_name().unwrap_or("recording.webm").to_string();
        let mime = field
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_string();
        if let Ok(bytes) = field.bytes().await {
            if !bytes.is_empty() {
                audio = Some((bytes.to_vec(), filename, mime));
                break;
            }
        }
    }
    let Some((bytes, filename, mime)) = audio else {
        return Json(json!({"error": "no audio data received"}));
    };

    // Pool first (`role = "stt"`, rotation on rate-limit/error), `stt.*`
    // settings as fallback — mirrored on the TTS side of this file.
    match crate::stt::transcribe_routed(&state.router, &state.settings, bytes, &filename, &mime)
        .await
    {
        Ok(text) => Json(json!({"ok": true, "text": text})),
        Err(e) => {
            tracing::warn!("STT transcription failed: {:#}", e);
            Json(json!({"error": format!("{:#}", e)}))
        }
    }
}

/// Speak an agent reply: `{text}` in, audio out. The upstream body is streamed
/// through as it synthesizes — never buffered here. Non-2xx statuses carry a
/// JSON `{error}` and mean "no server TTS for this reply": 503 when the `tts.*`
/// settings are incomplete, 502 when the provider errored or rate-limited.
/// The Chat page treats every failure the same way — fall back to the
/// browser's built-in speech synthesis (the pre-TTS behavior).
pub async fn speak_text(State(state): State<AppState>, Json(payload): Json<Value>) -> Response {
    let text = payload
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "no text to speak"})),
        )
            .into_response();
    }
    // An all-emoji / bare-fence reply reduces to nothing speakable for ANY
    // engine — reject before the ladder so the pool, the settings path and
    // Piper don't each rediscover it (and log it) in turn.
    if !crate::tts::has_speakable_text(&text) {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "no speakable text in this reply"})),
        )
            .into_response();
    }
    // Local Piper speaks before every hosted voice when it is enabled (see
    // `tts.piper.enabled`): free, offline, and never waits on a cloud key. The
    // dashboard's on-device engine is tried by the browser before this whole
    // endpoint (see axon-ui/src/lib/ttsLocal.js), so this rung is the second
    // step of: device → server Piper → cloud. Hosted voices only get the reply
    // when Piper is not installed, is switched off, or fails.
    if let Some(cfg) = crate::tts::piper_fallback_config(&state.settings) {
        match crate::tts::speak(&cfg, &text).await {
            Ok(audio) => {
                tracing::info!("speech served by local Piper voice '{}'", cfg.model);
                return speech_response(audio);
            }
            Err(e) => {
                tracing::warn!(
                    "Piper failed: {:#}, falling through to hosted voices",
                    e
                );
            }
        }
    }

    // Pool first: any model tagged role="tts" on the Models page routes through
    // the router, which rotates to the next key when one is rate-limited or out
    // of quota. `Ok(None)` means no such model exists at all — the settings
    // fallback below is then the whole configuration, exactly as before the
    // pool existed. A pool that exists but is exhausted still falls through to
    // settings, and past that to Piper: the local engine is the ultimate
    // fallback both when nothing is configured and when every hosted voice is
    // exhausted — free, offline, no keys, so a paid-pool outage degrades to a
    // robotic voice rather than silence.
    match crate::router::speak_with_router(&state.router, &state.settings, &text).await {
        Ok(Some(route)) => {
            tracing::debug!("speech served by pool model '{}'", route.model_name);
            return speech_response(route.audio);
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(
                "TTS pool could not serve this reply, trying tts.* settings: {:#}",
                e
            );
        }
    }

    match crate::tts::resolved_config(&state.settings, &state.router).await {
        Some(cfg) => match crate::tts::speak(&cfg, &text).await {
            Ok(audio) => speech_response(audio),
            Err(e) => {
                tracing::warn!(
                    "TTS synthesis failed ({}): {:#}, trying Piper",
                    cfg.model,
                    e
                );
                piper_fallback(&state, &text, e).await
            }
        },
        // Nothing configured at all — Piper *is* the voice when it's installed.
        None => {
            piper_fallback(
                &state,
                &text,
                anyhow::anyhow!("text-to-speech is not configured"),
            )
            .await
        }
    }
}

/// The last rung of the TTS ladder: local Piper on its first installed voice.
/// Piper being absent, switched off (`tts.piper.enabled`), or failing returns
/// the same non-2xx JSON the callers already treat as "no server TTS" (the Chat
/// page falls back to browser speech synthesis), so a missing install changes
/// nothing.
async fn piper_fallback(state: &AppState, text: &str, upstream_error: anyhow::Error) -> Response {
    let Some(cfg) = crate::tts::piper_fallback_config(&state.settings) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": format!("{upstream_error:#} — and Piper is not installed or is disabled (tts.piper.enabled). Add a model with role \"tts\" on the Models page (its key must resolve — put DEEPGRAM_API_KEY or the provider's variable in .env and restart), or set tts.base_url, tts.model and tts.api_key under Settings → Voice Replies, or install/enable Piper (deploy/setup-piper.sh).")
            })),
        )
            .into_response();
    };
    match crate::tts::speak(&cfg, text).await {
        Ok(audio) => {
            tracing::info!("speech served by local Piper voice '{}'", cfg.model);
            speech_response(audio)
        }
        Err(e) => {
            tracing::warn!("Piper fallback failed: {:#}", e);
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": format!("{upstream_error:#} — Piper fallback also failed: {e:#}")})),
            )
                .into_response()
        }
    }
}

/// Wrap synthesized audio in the HTTP response both TTS paths (pool and
/// settings) return. Streamed upstreams are piped through as they synthesize —
/// never buffered here — while Gemini's and Piper's already-assembled WAVs ship
/// as-is.
fn speech_response(audio: crate::tts::SpeechAudio) -> Response {
    match audio {
        crate::tts::SpeechAudio::Streamed(upstream) => {
            let content_type = upstream
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("audio/mpeg")
                .to_string();
            (
                [
                    (header::CONTENT_TYPE, content_type),
                    // Replies are one-shot and per-conversation; never cache.
                    (header::CACHE_CONTROL, "no-store".to_string()),
                ],
                Body::from_stream(upstream.bytes_stream()),
            )
                .into_response()
        }
        // Gemini's native API answers with one buffered WAV instead of a
        // stream; same headers, ready-made body.
        crate::tts::SpeechAudio::Buffered {
            content_type,
            bytes,
        } => (
            [
                (header::CONTENT_TYPE, content_type.to_string()),
                (header::CACHE_CONTROL, "no-store".to_string()),
            ],
            bytes,
        )
            .into_response(),
    }
}

/// Install a server-side Piper voice from the sherpa-onnx catalogue. Body:
/// `{voice}` (e.g. `en_US-amy-medium`). Runs the worker binary's one-shot
/// `--install-voice` mode, which downloads and extracts the tarball into the
/// same directory the automatic local rung scans. The response carries the
/// refreshed voice list so the Settings picker updates in place.
pub async fn install_piper_voice(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let voice = payload
        .get("voice")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if !crate::tts::valid_piper_voice_id(voice) {
        return Json(json!({
            "error": "voice id may only contain letters, digits, '.', '_' and '-'"
        }));
    }
    match crate::tts::install_piper_voice(&state.settings, voice).await {
        Ok(voices) => Json(json!({"ok": true, "voices": voices})),
        Err(e) => {
            tracing::warn!("Piper voice install '{}' failed: {:#}", voice, e);
            Json(json!({"error": format!("{e:#}")}))
        }
    }
}

/// Audio models available at a base URL, for the Settings page `stt.model` and
/// `tts.model` dropdowns. Body: `{kind?, base_url?, api_key?}` — `kind` picks
/// the catalogue ("stt" default, "tts" for speech synthesis); the page sends
/// its current (possibly unsaved) drafts, blanks fall back to the stored
/// settings of that kind, and `${VAR}` placeholders resolve settings-then-env
/// either way.
///
/// Fast path is the `provider_model_cache` row set the daily sweep maintains
/// under the synthetic providers `"stt"`/`"tts"`; a miss (e.g. a base URL just
/// typed into the field) does one live catalogue fetch and warms the cache.
/// An empty list means "nothing listable"; the UI falls back to free text.
pub async fn get_audio_models(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let is_tts = payload
        .get("kind")
        .and_then(|v| v.as_str())
        .is_some_and(|k| k.eq_ignore_ascii_case("tts"));
    let (cache_provider, base_url_key, api_key_key) = if is_tts {
        (
            crate::tts::TTS_CACHE_PROVIDER,
            "tts.base_url",
            "tts.api_key",
        )
    } else {
        (
            crate::stt::STT_CACHE_PROVIDER,
            "stt.base_url",
            "stt.api_key",
        )
    };

    let settings = &state.settings;
    let field = |name: &str, key: &str| -> String {
        let from_payload = payload
            .get(name)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let raw = from_payload.unwrap_or_else(|| settings.get_str(key, ""));
        settings.resolve(&raw).trim().to_string()
    };
    let base_url = field("base_url", base_url_key)
        .trim_end_matches('/')
        .to_string();
    if base_url.is_empty() {
        return Json(json!({"ok": true, "models": []}));
    }
    let api_key = field("api_key", api_key_key);

    // Piper's "catalogue" is a local directory scan — instant and always
    // current, so never serve it stale from the daily-swept cache (a voice
    // installed today wouldn't appear until tomorrow's sweep otherwise).
    let piper = is_tts && crate::tts::is_piper(&base_url);

    // Fast path: the daily-swept cache.
    if !piper {
        if let Ok(conn) = state.db.get() {
            let cached = crate::model_cache::read_cached(&conn, cache_provider, Some(&base_url));
            if !cached.is_empty() {
                return Json(json!({"ok": true, "models": cached}));
            }
        }
    }

    // Cache miss → one live fetch so a just-typed base URL still lists.
    let fetched = if is_tts {
        crate::tts::list_tts_models(&base_url, &api_key).await
    } else {
        crate::stt::list_stt_models(&base_url, &api_key).await
    };
    match fetched {
        Ok(choices) if !choices.is_empty() => {
            if !piper {
                if let Ok(conn) = state.db.get() {
                    let _ =
                        crate::model_cache::store(&conn, cache_provider, Some(&base_url), &choices);
                }
            }
            Json(json!({"ok": true, "models": choices}))
        }
        Ok(_) => Json(json!({"ok": true, "models": []})),
        Err(e) => {
            tracing::warn!("audio/models live fetch for '{}' failed: {:#}", base_url, e);
            Json(json!({"ok": true, "models": []}))
        }
    }
}
