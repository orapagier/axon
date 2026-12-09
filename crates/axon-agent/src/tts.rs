//! Shared text-to-speech powering spoken agent replies on the dashboard Chat
//! page.
//!
//! There are two ways in, tried in that order by `dashboard::api::audio`:
//!
//!   1. **The router pool** — any model tagged `role = "tts"` on the Models
//!      page. `router::speak_with_router` rotates through them the way the chat
//!      pools rotate, so a rate-limited or out-of-quota key fails over to the
//!      next instead of dropping the reply to the browser voice. This is where
//!      a bank of ElevenLabs keys lives. The engine itself is still synthesized
//!      by [`speak`] below — the pool only decides *which* config to hand it.
//!   2. **The `tts.*` settings** — the original single-endpoint path, still the
//!      whole configuration when no `role = "tts"` model exists, and the
//!      fallback when the pool is exhausted. Piper lives here permanently: it
//!      is a local offline engine with no API key, so it has no place in a
//!      table of keyed models — which makes it a good free last resort behind
//!      a paid pool.
//!
//! Engines, selected from the base URL (mirroring the `stt.*` voice-input
//! group):
//!   * Groq   — https://api.groq.com/openai/v1 + playai-tts + voice Fritz-PlayAI
//!   * OpenAI — https://api.openai.com/v1 + gpt-4o-mini-tts + voice alloy
//!   * Gemini — https://generativelanguage.googleapis.com/v1beta/openai +
//!     gemini-2.5-flash-preview-tts + voice Kore. Google exposes no
//!     `/audio/speech` route (not even on its OpenAI-compat layer), so Gemini
//!     base URLs are detected and served through the native
//!     `models/{model}:generateContent` speech API instead, with the returned
//!     PCM wrapped in a WAV header for the browser.
//!   * ElevenLabs — https://api.elevenlabs.io/v1. Not OpenAI-compatible on any
//!     axis: it authenticates with `xi-api-key` rather than a bearer token, the
//!     voice is an opaque id in the *request path* (so a voice is mandatory and
//!     is not a name), and `model_id` names only the engine
//!     (eleven_multilingual_v2, eleven_flash_v2_5). Served through the
//!     `/stream` variant. Its failure codes do not mean what they look like —
//!     see [`elevenlabs_failure_kind`].
//!   * Piper  — `tts.base_url = "piper"` selects a local, offline engine
//!     instead of an HTTP host: `tts.model` names a voice directory (e.g.
//!     `en_US-lessac-medium`) installed under [`piper_models_dir`]. Synthesis
//!     runs in a **separate worker process** — the `axon-local-tts` binary in
//!     `--stdio` mode (sherpa-onnx driving the same Piper VITS models) — kept
//!     warm while a reply is being spoken and killed after
//!     `tts.piper.idle_secs` of silence (default 600). No API key, no network
//!     round-trip, zero marginal cost.
//!
//!     Why a process and not an in-process engine: sherpa-onnx used to be
//!     linked straight into the agent, and dropping the engine after the idle
//!     window did **not** give its memory back — glibc keeps the freed pages
//!     in per-thread malloc arenas (the blocking pool hands synthesis to a
//!     different thread each time), so RSS sat ~250 MB above baseline after
//!     the first reply and crept up with every conversation. Process exit is
//!     the only reliable way to return onnxruntime's memory to the OS, so idle
//!     RSS is back to the old piper binary's baseline, while sentences after
//!     the first still skip the model load (~0.3 s each vs ~0.85 s for the
//!     old one-process-per-sentence binary). (The rhasspy `piper` binary
//!     itself can't be used: that 2023 release rejects the IR-9 voice models
//!     currently published, and its phonemizer rejects the multi-codepoint
//!     diphthong entries in current voice configs.)
//!
//!     Voice layout: each voice is a subdirectory of [`piper_models_dir`]
//!     extracted from a sherpa-onnx `tts-models` release tarball — one
//!     `*.onnx` plus `tokens.txt` and `espeak-ng-data/`. `tts.piper.*`
//!     overrides: `noise_scale` / `noise_w` are engine-build knobs (changing
//!     them restarts the worker once), while `length_scale` applies per request
//!     (as its inverse, `speed`). `tts.piper.worker` points at the worker
//!     binary when it is not installed next to the agent or on PATH. The old
//!     `sentence_silence` setting has no equivalent in the engine and is no
//!     longer read.
//!
//! Also owns the TTS model listing that feeds the Settings page `tts.model`
//! dropdown: `GET {base_url}/models` filtered down to speech-synthesis ids
//! for HTTP hosts, or the installed voice directories for Piper. Cached in
//! `provider_model_cache` under the provider key `"tts"`.
//!
//! TTS is strictly best-effort: every caller falls back to its non-audio
//! behavior (the browser's speechSynthesis, or plain text) when this module
//! reports "not configured" or any upstream failure — rate limits included.

use crate::config::RuntimeSettings;
use crate::providers::ModelChoice;
use anyhow::Context;
use once_cell::sync::Lazy;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Once;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Hosted speech endpoints cap the `input` field (OpenAI: 4096 chars). Long
/// agent replies are truncated to this many characters rather than erroring —
/// a spoken lead-in beats no audio at all.
pub const MAX_TTS_CHARS: usize = 4000;

/// Cache key under which TTS catalogues live in `provider_model_cache`.
/// Synthetic, like `stt::STT_CACHE_PROVIDER` — never a real chat provider.
pub const TTS_CACHE_PROVIDER: &str = "tts";

// Own client rather than the streaming chat client: synthesis latency scales
// with reply length, so it gets the same generous-but-bounded timeout as STT.
static HTTP_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .user_agent("axon-agent/1.0")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .expect("build TTS HTTP client")
});

/// Optional Piper synthesis overrides read from `tts.piper.*`. Each is `None`
/// when the setting is blank or unparseable, in which case the engine keeps
/// the voice model's own baked-in default — so an untouched install behaves
/// exactly as before. Only consulted for the Piper backend; ignored by the
/// hosted engines. (The previous `tts.piper.sentence_silence` setting has no
/// equivalent in the sherpa-onnx engine and is no longer read.)
#[derive(Debug, Clone, Default)]
pub struct PiperOptions {
    /// Speaking pace. >1 slows down, which usually reads as more natural; <1
    /// speeds up. Applied at generation time as its inverse — the engine's
    /// `speed` — so changing it never reloads the model.
    pub length_scale: Option<f32>,
    /// Generator noise / expressiveness (default 0.667). Engine-build knob.
    pub noise_scale: Option<f32>,
    /// Phoneme-width variability / cadence (default 0.8). Engine-build knob.
    pub noise_w: Option<f32>,
    /// Explicit path to the `axon-local-tts` worker binary (`tts.piper.worker`).
    /// `None` → `AXON_TTS_WORKER`, then next to the agent binary, then PATH.
    pub worker: Option<String>,
    /// Seconds the worker stays alive after the last sentence
    /// (`tts.piper.idle_secs`, default [`TTS_IDLE_UNLOAD`]).
    pub idle_secs: Option<u64>,
}

/// Resolved `tts.*` settings. `None` from [`config_from_settings`] means voice
/// replies are not configured (no base URL or no model).
#[derive(Debug, Clone)]
pub struct TtsConfig {
    pub base_url: String,
    pub model: String,
    pub voice: String,
    pub api_key: String,
    pub piper: PiperOptions,
}

/// Read and `${VAR}`-resolve the `tts.*` settings. Returns `None` when
/// `tts.base_url` or `tts.model` is blank — callers treat that as "voice
/// replies disabled" and keep their non-audio behavior.
pub fn config_from_settings(settings: &RuntimeSettings) -> Option<TtsConfig> {
    let base_url = settings.resolve(&settings.get_str("tts.base_url", ""));
    let base_url = base_url.trim().trim_end_matches('/').to_string();
    // `tts.base_url = "piper"` is the same server engine as the automatic
    // first rung, so the enable switch applies to both.
    if is_piper(&base_url) && !piper_enabled(settings) {
        return None;
    }
    let mut model = settings.resolve(&settings.get_str("tts.model", ""));
    model = model.trim().to_string();
    // The dedicated Piper picker wins when the base URL selects Piper, so a
    // voice chosen on the Settings page applies without also editing tts.model.
    if is_piper(&base_url) {
        let picked = settings.resolve(&settings.get_str("tts.piper.voice", ""));
        if !picked.trim().is_empty() {
            model = picked.trim().to_string();
        }
    }
    if base_url.is_empty() || model.is_empty() {
        return None;
    }
    let voice = settings.resolve(&settings.get_str("tts.voice", ""));
    let api_key = settings.resolve(&settings.get_str("tts.api_key", ""));
    Some(TtsConfig {
        base_url,
        model,
        voice: voice.trim().to_string(),
        api_key: api_key.trim().to_string(),
        piper: piper_options(settings),
    })
}

/// The server Piper engine is on unless `tts.piper.enabled` says otherwise.
/// Turning it off removes both the automatic first rung and the last-resort
/// fallback; hosted pool / `tts.*` voices then carry every reply.
fn piper_enabled(settings: &RuntimeSettings) -> bool {
    settings.get_bool("tts.piper.enabled", true)
}

/// The `tts.piper.*` synthesis overrides, shared by the settings path and the
/// automatic Piper fallback (both must honor the same tuning).
fn piper_options(settings: &RuntimeSettings) -> PiperOptions {
    let worker = settings.resolve(&settings.get_str("tts.piper.worker", ""));
    let worker = worker.trim();
    PiperOptions {
        length_scale: piper_f32(settings, "tts.piper.length_scale"),
        noise_scale: piper_f32(settings, "tts.piper.noise_scale"),
        noise_w: piper_f32(settings, "tts.piper.noise_w"),
        worker: (!worker.is_empty()).then(|| worker.to_string()),
        idle_secs: settings
            .get_str("tts.piper.idle_secs", "")
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|s| *s > 0),
    }
}

/// Resolve the `tts.*` settings into a config. When `tts.model` names a
/// `role = "tts"` pool model, that row's own connection details apply — the
/// Settings dropdown lists pool names so a selection needs no base_url/key
/// typing (the row's `voice` falls back to the global `tts.voice`, the same
/// rule the pool itself uses). Otherwise the literal `tts.*` fields are used.
/// A named row whose key does not resolve (`${VAR}` still literal) is skipped —
/// sending the placeholder as a credential just earns a provider 401.
pub async fn resolved_config(
    settings: &RuntimeSettings,
    router: &crate::router::SharedRouter,
) -> Option<TtsConfig> {
    let model = settings.resolve(&settings.get_str("tts.model", ""));
    if let Some(m) =
        crate::router::pool_model_by_name(router, crate::router::TTS_ROLE, &model).await
    {
        let key = settings.resolve(&m.api_key);
        let k = key.trim();
        if !k.is_empty() && !(k.starts_with("${") && k.ends_with('}')) {
            return Some(crate::router::tts_config_for(
                &m,
                m.model_id.split(',').next().unwrap_or("").trim(),
                &key,
                settings,
            ));
        }
    }
    config_from_settings(settings)
}

/// Config for the local Piper engine. The voice is the one picked under
/// `tts.piper.voice` (or `tts.model` when the base URL already selects Piper);
/// if neither names an installed voice, the first installed voice is used. The
/// automatic local rung and the Settings path therefore speak with the same
/// voice the dashboard shows, instead of silently ignoring the picker.
/// `None` when no voice is installed, in which case callers keep their no-TTS
/// behavior (the browser's speech synthesis).
pub fn piper_fallback_config(settings: &RuntimeSettings) -> Option<TtsConfig> {
    if !piper_enabled(settings) {
        return None;
    }
    let installed = piper_voices_in(&piper_models_dir());
    let ids: Vec<String> = installed.iter().map(|c| c.id.clone()).collect();
    let preferred = settings.resolve(&settings.get_str("tts.piper.voice", ""));
    let settings_model = settings.resolve(&settings.get_str("tts.model", ""));
    let base_is_piper = is_piper(&settings.resolve(&settings.get_str("tts.base_url", "")));
    let voice = pick_piper_voice(
        &preferred,
        if base_is_piper { &settings_model } else { "" },
        &ids,
    )?;
    Some(TtsConfig {
        base_url: PIPER_SENTINEL.to_string(),
        model: voice,
        voice: String::new(),
        api_key: String::new(),
        piper: piper_options(settings),
    })
}

/// First acceptable Piper voice: the explicit pick, then the `tts.model` pick
/// (when `tts.base_url` is already `piper`), then the first installed voice.
/// Split out so the precedence is testable without a real settings DB.
fn pick_piper_voice(preferred: &str, settings_model: &str, installed: &[String]) -> Option<String> {
    for pick in [preferred.trim(), settings_model.trim()] {
        if !pick.is_empty() && installed.iter().any(|v| v == pick) {
            return Some(pick.to_string());
        }
    }
    installed.first().cloned()
}

/// Read a numeric `tts.piper.*` override from settings.
fn piper_f32(settings: &RuntimeSettings, key: &str) -> Option<f32> {
    parse_piper_f32(&settings.get_str(key, ""))
}

/// Parse a `tts.piper.*` override value. Blank, non-numeric, or non-finite →
/// `None` (Piper falls back to the model's own default for that flag); a
/// negative value is likewise rejected since none of these flags accept one.
fn parse_piper_f32(raw: &str) -> Option<f32> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    raw.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

/// Is there anything left to say once markdown, URLs, emoji and the rest are
/// stripped? A reply that is entirely a code fence, a bare link, or emoji
/// reduces to "" and [`speak`] rejects it.
///
/// Exposed because that rejection is a property of the *text*, not of any
/// model: the router has to know not to book it as a model failure, or a few
/// emoji-only replies in a row would trip the consecutive-error threshold and
/// park a perfectly healthy speech key until midnight.
pub fn has_speakable_text(text: &str) -> bool {
    !plain_text_for_speech(text).trim().is_empty()
}

/// Clamp speech input to [`MAX_TTS_CHARS`] on a char boundary.
fn clamp_input(text: &str) -> String {
    text.chars().take(MAX_TTS_CHARS).collect()
}

/// Agent replies are markdown; an utterance needs speakable prose only.
/// Server-side mirror of ChatPage.vue's `plainTextForSpeech`, because not every
/// caller strips before POSTing — the Android client streams raw reply tokens
/// sentence-by-sentence straight to `/api/audio/speech`, which had every engine
/// (Piper especially) reading asterisks, fences, and link URLs aloud.
///
/// Beyond markdown it drops the noise a listener does not want spelled out
/// character by character — email addresses (bare, and the `<…>` form mail
/// clients wrap around them), URLs, emoji, RFC-2822 timezone cruft (` +0000`,
/// `(PDT)`), and list bullets — while keeping the surrounding sender/subject
/// prose. Idempotent, so the dashboard's already-stripped text passes through
/// unchanged.
fn plain_text_for_speech(md: &str) -> String {
    static FENCED: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)```.*?```").unwrap());
    static INLINE_CODE: Lazy<Regex> = Lazy::new(|| Regex::new(r"`([^`]+)`").unwrap());
    static IMAGE: Lazy<Regex> = Lazy::new(|| Regex::new(r"!\[[^\]]*\]\([^)]*\)").unwrap());
    static LINK: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[([^\]]+)\]\([^)]*\)").unwrap());
    static HEADING: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?m)^#{1,6}\s+").unwrap());
    // `<…>` wrapping an address (contains `@` or `:`), then bare emails, then
    // URLs. Order matters: markdown links are unwrapped above first, so the URL
    // sweep only hits genuinely bare links, not a link's visible text.
    static ANGLE_ADDR: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]*[@:][^>]*>").unwrap());
    static EMAIL: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}").unwrap());
    static URL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(?:https?://|www\.)\S+").unwrap());
    // RFC-2822 date tail: numeric offset (` +0000`) and the parenthesized zone
    // abbreviation. Kept deliberately narrow so real acronyms like "(NASA)" are
    // left alone; the human-readable date itself is untouched.
    static TZ_OFFSET: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s[+\-]\d{4}\b").unwrap());
    static TZ_ABBR: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"\((?:UTC|GMT|[PMCE][SD]T|BST|CET|CEST|EET|IST|JST|PHT|AEST)\)").unwrap()
    });
    static BULLET: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"^[ \t]*(?:[-+*•]|\d{1,3}[.)])[ \t]+(.*)$").unwrap());
    static SENTENCE_END: Lazy<Regex> =
        Lazy::new(|| Regex::new(r#"[.!?:;,…][)\]"'”’]*$"#).unwrap());
    static WS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());

    let s = FENCED.replace_all(md, " Code block omitted. ");
    let s = INLINE_CODE.replace_all(&s, "$1");
    // A streamed chunk can hold an opening fence whose close never arrived;
    // don't let the backticks reach the voice.
    let s = s.replace("```", " ");
    let s = IMAGE.replace_all(&s, "");
    let s = LINK.replace_all(&s, "$1");
    let s = ANGLE_ADDR.replace_all(&s, " ");
    let s = EMAIL.replace_all(&s, " ");
    let s = URL.replace_all(&s, " ");
    let s = HEADING.replace_all(&s, "");
    let s = TZ_OFFSET.replace_all(&s, " ");
    let s = TZ_ABBR.replace_all(&s, " ");
    // List items are separate spoken sentences. Drop the marker and add a
    // stop when the model omitted one, so the voice pauses and drops its
    // pitch between items instead of running them together. Runs after the
    // email/URL sweeps so a removed trailing address can't leave a stray stop.
    let s = s
        .split('\n')
        .map(|line| match BULLET.captures(line) {
            Some(caps) => {
                let item = caps.get(1).map_or("", |m| m.as_str()).trim();
                if item.is_empty() || SENTENCE_END.is_match(item) {
                    item.to_string()
                } else {
                    format!("{item}.")
                }
            }
            None => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    let s: String = s.chars().filter(|c| !is_speech_noise_char(*c)).collect();
    let s = WS.replace_all(&s, " ").trim().to_string();
    // A fragment with no sentence ending makes VITS/Piper run into the next
    // chunk; give it a full stop. Idempotent, so already-punctuated prose and
    // the dashboard's normalized text pass through unchanged.
    if s.is_empty() || SENTENCE_END.is_match(&s) {
        s
    } else {
        format!("{s}.")
    }
}

/// Characters dropped before synthesis: leftover markdown emphasis/quote
/// markers, stray angle brackets, and emoji / pictographic symbols a voice
/// would mispronounce or read aloud as their name.
fn is_speech_noise_char(c: char) -> bool {
    if matches!(c, '*' | '_' | '~' | '>' | '#' | '<') {
        return true;
    }
    matches!(c as u32,
        0x1F000..=0x1FAFF   // playing cards/dominoes + emoji & pictographs (incl. flags)
        | 0x2600..=0x27BF   // misc symbols + dingbats (☀ ✅ ❤ …)
        | 0x2B00..=0x2BFF   // misc symbols and arrows (⭐ …)
        | 0x2300..=0x23FF   // misc technical (⏰ ⌚ ▶ …)
        | 0x2500..=0x25FF   // box drawing + geometric shapes (● ▪ …)
        | 0xFE00..=0xFE0F   // emoji variation selectors
        | 0x200D            // zero-width joiner
    )
}

/// Synthesized speech ready to send to the browser. OpenAI-shaped hosts stream
/// as they synthesize; the Gemini path buffers, because the audio arrives as
/// one base64 blob inside a JSON envelope.
pub enum SpeechAudio {
    /// Upstream response confirmed 2xx — pipe its byte stream through.
    Streamed(reqwest::Response),
    /// Fully assembled audio (Gemini PCM wrapped as WAV).
    Buffered {
        content_type: &'static str,
        bytes: Vec<u8>,
    },
}

/// Native-API root for Google's Gemini endpoint, or `None` for every other
/// host. Accepts whatever the user pasted — the OpenAI-compat URL
/// (`…/v1beta/openai`), a versioned root (`…/v1beta`), or the bare domain —
/// and normalizes to the versioned root that `models/{m}:generateContent`
/// hangs off.
fn gemini_native_root(base_url: &str) -> Option<String> {
    if !base_url.contains("generativelanguage.googleapis.com") {
        return None;
    }
    let root = base_url
        .trim_end_matches('/')
        .trim_end_matches("/openai")
        .trim_end_matches('/');
    if root.ends_with("/v1beta") || root.ends_with("/v1alpha") || root.ends_with("/v1") {
        Some(root.to_string())
    } else {
        Some(format!("{}/v1beta", root))
    }
}

/// Provider default voice, used when a model row and the `tts.voice` setting
/// both leave the voice blank — so a `role = "tts"` row needs nothing but a
/// model_id and a key to speak. Female defaults, per the user's preference.
/// Keyed on base_url (the same signal the engine dispatch below uses) plus the
/// model id, because Groq's voice *names* differ per model family: playai-tts
/// takes `X-PlayAI` names, the Orpheus models (playai-tts's successor) take
/// lowercase names. An unknown host gets `None` — the voice field stays blank
/// and the OpenAI path omits it, so the host's own default or error applies.
fn default_voice(base_url: &str, model: &str) -> Option<&'static str> {
    let url = base_url.to_ascii_lowercase();
    let m = model.to_ascii_lowercase();
    if url.contains("groq") {
        if m.contains("orpheus") {
            Some("autumn")
        } else {
            Some("Arista-PlayAI")
        }
    } else if url.contains("api.openai.com") {
        Some("nova")
    } else if url.contains("generativelanguage.googleapis.com") {
        Some("Kore")
    } else if url.contains("elevenlabs") {
        // Rachel — the canonical pre-made voice, present on every account.
        Some("21m00Tcm4TlvDq8ikWAM")
    } else {
        None
    }
}

/// Deepgram Speak URL. A row's `base_url` already carries the API version
/// (`https://api.deepgram.com/v1`), but the Speak routes are versioned
/// themselves — appending `/v1/speak` verbatim yields `/v1/v1/speak`, a 404.
fn deepgram_speak_url(base_url: &str, model: &str) -> String {
    let root = base_url.trim().trim_end_matches('/');
    let root = root.strip_suffix("/v1").unwrap_or(root);
    if model.starts_with("flux") {
        // MP3 is the batch /v2/speak default; asked for explicitly so a future
        // default change can't silently switch us back to raw PCM (~5x larger,
        // and it can't be streamed to the browser as-is). No bit_rate: Deepgram
        // doesn't document Flux's allowed values, and a wrong one is a 400.
        format!("{}/v2/speak?model={}&encoding=mp3", root, model)
    } else {
        // Ask for MP3 explicitly. Deepgram's own docs disagree on the REST
        // default (mp3 vs linear16 WAV); WAV is ~5x larger per sentence, and the
        // clients wait for the whole body before playing.
        format!(
            "{}/v1/speak?model={}&encoding=mp3&bit_rate=48000",
            root, model
        )
    }
}

/// Deepgram's native Speak API: the voice IS the model (`aura-2-thalia-en` —
/// the model id names a speaker, not an engine), auth uses the `Token` scheme,
/// text rides in a JSON body, and the audio streams back. A row's `voice`
/// field overrides the spoken voice when set — the same "who speaks" rule
/// every other engine follows.
///
/// Two model families, two endpoints (Deepgram serves them strictly apart):
///   * `aura-*`  → `/v1/speak`, mp3 streamed back.
///   * `flux-*`  → `/v2/speak` (batch REST), mp3 streamed back.
async fn speak_deepgram(cfg: &TtsConfig, input: &str) -> anyhow::Result<SpeechAudio> {
    // Both families cap input (Aura at 2000, Flux similar) — truncate rather
    // than hand back a 400.
    let input: String = input.chars().take(2000).collect();
    let model = if cfg.voice.trim().is_empty() {
        cfg.model.trim()
    } else {
        cfg.voice.trim()
    };
    let url = deepgram_speak_url(&cfg.base_url, model);
    let mut req = HTTP_CLIENT
        .post(&url)
        .json(&serde_json::json!({ "text": input }));
    // Only attach auth when there is a key — "Token " reads as bad credentials
    // upstream instead of the missing-configuration case it actually is.
    if !cfg.api_key.trim().is_empty() {
        req = req.header("Authorization", format!("Token {}", cfg.api_key.trim()));
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("speech request to {}", url))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(300).collect();
        anyhow::bail!("speech synthesis failed ({}): {}", status, snippet);
    }

    // Both families now answer with MP3, so the body is piped straight through
    // as it synthesizes instead of being collected and wrapped in a WAV here.
    Ok(SpeechAudio::Streamed(resp))
}

/// Audio container to request from an OpenAI-shaped `/audio/speech` host. MP3
/// everywhere it works (small, universally playable), except Groq's Orpheus
/// models, which reject every other value with a 400 —
/// "response_format must be one of [wav]" — a request-shape failure the router
/// would otherwise book against a perfectly healthy key.
fn response_format_for(base_url: &str, model: &str) -> &'static str {
    if base_url.to_ascii_lowercase().contains("groq")
        && model.to_ascii_lowercase().contains("orpheus")
    {
        "wav"
    } else {
        "mp3"
    }
}

/// Synthesize speech, picking the engine from the base URL: `"piper"` runs the
/// local offline worker process, Gemini hosts go through the native `generateContent`
/// speech API, everything else POSTs the OpenAI-shaped `{base_url}/audio/speech`.
/// For the OpenAI path `voice` is omitted when blank so hosts that require one
/// answer with their own explicit 400 (which the caller treats like any other
/// failure: log and fall back).
pub async fn speak(cfg: &TtsConfig, text: &str) -> anyhow::Result<SpeechAudio> {
    let input = clamp_input(&plain_text_for_speech(text));
    if input.is_empty() {
        anyhow::bail!("no text to speak");
    }

    // Voice fallback: row voice → `tts.voice` setting (already merged into the
    // config by the caller) → provider default. One point of application so
    // every engine path and every config source (pool, settings, Piper
    // fallback) behaves the same.
    let mut cfg = cfg.clone();
    if cfg.voice.trim().is_empty() {
        if let Some(v) = default_voice(&cfg.base_url, &cfg.model) {
            cfg.voice = v.to_string();
        }
    }

    if is_piper(&cfg.base_url) {
        return speak_piper(&cfg, &input).await;
    }

    if let Some(root) = gemini_native_root(&cfg.base_url) {
        return speak_gemini(&cfg, &root, &input).await;
    }

    if is_elevenlabs(&cfg.base_url) {
        return speak_elevenlabs(&cfg, &input).await;
    }

    if crate::providers::is_deepgram(&cfg.base_url) {
        return speak_deepgram(&cfg, &input).await;
    }

    let mut body = serde_json::json!({
        "model": cfg.model,
        "input": input,
        "response_format": response_format_for(&cfg.base_url, &cfg.model),
    });
    if !cfg.voice.is_empty() {
        body["voice"] = serde_json::Value::String(cfg.voice.clone());
    }

    let url = format!("{}/audio/speech", cfg.base_url);
    let mut req = HTTP_CLIENT.post(&url).json(&body);
    if !cfg.api_key.is_empty() {
        req = req.header("Authorization", format!("Bearer {}", cfg.api_key));
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("speech request to {}", url))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(300).collect();
        anyhow::bail!("speech synthesis failed ({}): {}", status, snippet);
    }
    Ok(SpeechAudio::Streamed(resp))
}

/// Gemini's speech API: `models/{model}:generateContent` with an AUDIO
/// response modality. The audio comes back base64-encoded inside the JSON
/// (16-bit PCM, mono, rate declared in the part's mimeType) — decoded here and
/// wrapped in a WAV header, since browsers won't play headerless PCM.
async fn speak_gemini(cfg: &TtsConfig, root: &str, input: &str) -> anyhow::Result<SpeechAudio> {
    // Google catalogues list ids as "models/gemini-…"; the URL path adds its
    // own "models/" segment.
    let model = cfg.model.trim_start_matches("models/");
    // A voice name is provider-specific, so a blank setting gets a known-good
    // Gemini prebuilt voice rather than being omitted.
    let voice = if cfg.voice.is_empty() {
        "Kore"
    } else {
        cfg.voice.as_str()
    };
    let body = serde_json::json!({
        "contents": [{"parts": [{"text": input}]}],
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": voice}}}
        }
    });

    let url = format!("{}/models/{}:generateContent", root, model);
    let mut req = HTTP_CLIENT.post(&url).json(&body);
    if !cfg.api_key.is_empty() {
        req = req.header("x-goog-api-key", cfg.api_key.clone());
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("speech request to {}", url))?;
    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let snippet: String = body_text.chars().take(300).collect();
        anyhow::bail!("speech synthesis failed ({}): {}", status, snippet);
    }

    let parsed: serde_json::Value =
        serde_json::from_str(&body_text).context("parse Gemini speech response")?;
    let Some((mime, data_b64)) = find_inline_audio(&parsed) else {
        let snippet: String = body_text.chars().take(300).collect();
        anyhow::bail!("no audio in Gemini response: {}", snippet);
    };
    use base64::Engine as _;
    let pcm = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .context("decode Gemini audio payload")?;
    let rate = pcm_rate_from_mime(&mime).unwrap_or(24_000);
    Ok(SpeechAudio::Buffered {
        content_type: "audio/wav",
        bytes: wav_from_pcm16(&pcm, rate, 1),
    })
}

/// True for an ElevenLabs endpoint. Matched on the host so any of their
/// regional residency domains (`api.eu.residency.elevenlabs.io`, …) route here
/// too, not just the default `api.elevenlabs.io`.
pub fn is_elevenlabs(base_url: &str) -> bool {
    base_url.to_ascii_lowercase().contains("elevenlabs.io")
}

/// Default ElevenLabs engine when a model row leaves `model_id` blank — their
/// own documented default for the convert endpoint.
const ELEVENLABS_DEFAULT_MODEL: &str = "eleven_multilingual_v2";

/// Synthesize via ElevenLabs. Unlike every other hosted engine here this is not
/// OpenAI-shaped:
///   * the voice is a path segment, not a body field — so `cfg.voice` is
///     *required*, and it is an opaque id (`21m00Tcm4TlvDq8ikWAM`), not a name;
///   * auth is the `xi-api-key` header, not `Authorization: Bearer`;
///   * `model_id` names the engine (eleven_multilingual_v2, eleven_flash_v2_5).
///
/// Uses the `/stream` variant so audio starts flowing before the whole
/// utterance is synthesized — both clients (ChatPage's `StreamingSpeech` and
/// the Android `StreamingTts`) already play sentence-by-sentence, so this is
/// the difference between a sentence's worth of latency and a syllable's.
///
/// Errors are deliberately verbose about *which* failure it was: the router's
/// pool rotation keys off the text (see `elevenlabs_failure_kind`), and
/// ElevenLabs reports a spent character quota as a 401 rather than a 429.
async fn speak_elevenlabs(cfg: &TtsConfig, input: &str) -> anyhow::Result<SpeechAudio> {
    if cfg.voice.is_empty() {
        anyhow::bail!(
            "ElevenLabs needs a voice id — the voice is part of the request path, so there is \
             no provider default. Set the model's Voice on the Models page (or `tts.voice` for \
             the settings fallback); pick one from the dropdown or copy its id from \
             https://elevenlabs.io/app/voice-library"
        );
    }
    let model = if cfg.model.trim().is_empty() {
        ELEVENLABS_DEFAULT_MODEL
    } else {
        cfg.model.trim()
    };

    let url = format!(
        "{}/text-to-speech/{}/stream?output_format=mp3_44100_128",
        crate::providers::list::elevenlabs_root(&cfg.base_url),
        cfg.voice
    );
    let body = serde_json::json!({
        "text": input,
        "model_id": model,
    });
    let resp = HTTP_CLIENT
        .post(&url)
        .header("xi-api-key", cfg.api_key.clone())
        .json(&body)
        .send()
        .await
        .with_context(|| format!("speech request to {}", url))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(300).collect();
        anyhow::bail!("speech synthesis failed ({}): {}", status, snippet);
    }
    Ok(SpeechAudio::Streamed(resp))
}

/// How the router should treat an ElevenLabs failure. Their status codes do not
/// mean what the generic classifier assumes, and getting this wrong is the
/// difference between "rotate to the next key for 5 seconds" and "disable this
/// key forever":
///
///   * **401 + `quota_exceeded`** is an exhausted *character quota*, not a bad
///     key. The generic classifier sees "401 Unauthorized" and files it as
///     `invalid_key`, which Homeostasis auto-disable will happily park
///     permanently — so a key that would have come back next billing cycle is
///     retired instead. Treated as a long (daily) cooldown.
///   * **429 + `too_many_concurrent_requests`** is a burst collision against the
///     plan's concurrency cap (2 on free, 5 on Creator, …), which clears in
///     *seconds*. The default per-minute cooldown would bench a perfectly good
///     key for a full minute over one overlapping sentence.
///   * **429 + `system_busy`** is ElevenLabs being overloaded — also transient.
///
/// Anything else falls through to the generic handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevenLabsFailure {
    /// Character quota spent; back at the next billing reset.
    QuotaExceeded,
    /// Concurrency cap or upstream congestion; back in seconds.
    Transient,
    /// Not an ElevenLabs-specific condition.
    Other,
}

/// Classify an ElevenLabs error string. Matches on the `detail.status` values
/// their API returns rather than on the HTTP code alone, precisely because the
/// code alone is misleading.
pub fn elevenlabs_failure_kind(err: &str) -> ElevenLabsFailure {
    let e = err.to_ascii_lowercase();
    if e.contains("quota_exceeded") || e.contains("insufficient_credits") {
        return ElevenLabsFailure::QuotaExceeded;
    }
    if e.contains("too_many_concurrent_requests") || e.contains("system_busy") {
        return ElevenLabsFailure::Transient;
    }
    ElevenLabsFailure::Other
}

/// `tts.base_url` value that selects the local Piper engine instead of an
/// HTTP host.
const PIPER_SENTINEL: &str = "piper";

/// Pub so `dashboard::api::audio` can route Piper voice listings around the
/// `provider_model_cache` (the local directory scan is instant and always
/// current, unlike the daily-swept cache).
pub fn is_piper(base_url: &str) -> bool {
    base_url.trim().eq_ignore_ascii_case(PIPER_SENTINEL)
}

/// Default for how long the worker process stays alive after the last
/// sentence (`tts.piper.idle_secs` overrides). Long enough to span the gaps
/// between sentences of one reply and a quick follow-up question; short enough
/// that an idle server holds none of the engine's ~300 MB.
const TTS_IDLE_UNLOAD: Duration = Duration::from_secs(600);
/// How often the reaper checks whether the worker has gone idle.
const TTS_IDLE_TICK: Duration = Duration::from_secs(15);
/// Upper bound on one synthesis round-trip. Generous — a single request may
/// carry a whole reply (up to [`MAX_TTS_CHARS`]) on a slow CPU — but finite, so
/// a wedged worker is killed and replaced instead of stalling every later
/// reply behind the mutex.
const WORKER_REPLY_TIMEOUT: Duration = Duration::from_secs(180);
/// Magic prefix of every worker response frame (see axon-local-tts `--stdio`).
const WORKER_FRAME_MAGIC: &[u8; 4] = b"AXTS";
/// Sanity cap on a frame's payload: 4000 chars of speech is a few minutes of
/// 22 kHz 16-bit mono (~10 MB). Anything far beyond that is a corrupt stream.
const WORKER_MAX_FRAME: u32 = 64 * 1024 * 1024;
/// Worker binary name, looked up next to the agent and then on PATH.
const WORKER_BIN: &str = "axon-local-tts";

/// A running `axon-local-tts --stdio` child plus the pipes we talk to it on.
struct TtsWorker {
    /// Voice + engine-build knobs this process was started with.
    key: String,
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    last_used: Instant,
    idle: Duration,
}

impl TtsWorker {
    /// Graceful stop: closing stdin makes the worker's read loop end and the
    /// process exit (handing all of its memory back to the OS); a worker that
    /// doesn't leave promptly is killed. Runs detached so neither the reaper
    /// nor a request ever waits on it.
    fn shutdown(self) {
        let TtsWorker {
            mut child, stdin, ..
        } = self;
        drop(stdin);
        tokio::spawn(async move {
            if tokio::time::timeout(Duration::from_secs(3), child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
            }
        });
    }
}

/// The single warm worker. One slot bounds the footprint to one voice while
/// speaking and zero when idle. An async mutex, held across the round-trip,
/// serializes synthesis (it is CPU-bound — queueing delays a sentence slightly
/// instead of starving a small server) without parking a runtime thread.
static WORKER: Lazy<tokio::sync::Mutex<Option<TtsWorker>>> =
    Lazy::new(|| tokio::sync::Mutex::new(None));

/// One idle reaper task for the process lifetime.
static UNLOAD_REAPER: Once = Once::new();

/// True once the worker has been unused for `idle`. Split out so the reaper's
/// only decision is testable without spawning a process.
fn idle_expired(last_used: Instant, now: Instant, idle: Duration) -> bool {
    now.saturating_duration_since(last_used) >= idle
}

fn schedule_idle_unload() {
    UNLOAD_REAPER.call_once(|| {
        tokio::spawn(async {
            loop {
                tokio::time::sleep(TTS_IDLE_TICK).await;
                // try_lock: a held lock means a synthesis is in flight, which
                // is the opposite of idle — check again next tick.
                let Ok(mut slot) = WORKER.try_lock() else {
                    continue;
                };
                let idle = slot
                    .as_ref()
                    .is_some_and(|w| idle_expired(w.last_used, Instant::now(), w.idle));
                if idle {
                    if let Some(w) = slot.take() {
                        tracing::debug!("Piper worker idle — stopping it to free its memory");
                        w.shutdown();
                    }
                }
            }
        });
    });
}

/// Resolve the worker binary: explicit `tts.piper.worker` setting →
/// `AXON_TTS_WORKER` env → `axon-local-tts` beside the running agent binary →
/// bare name (PATH lookup). Split from the environment so it's testable.
fn resolve_worker_binary(
    setting: Option<&str>,
    env: Option<&str>,
    agent_exe: Option<&Path>,
) -> PathBuf {
    let file = format!("{WORKER_BIN}{}", std::env::consts::EXE_SUFFIX);
    if let Some(p) = setting.map(str::trim).filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = env.map(str::trim).filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(sibling) = agent_exe.map(|exe| exe.with_file_name(&file)) {
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(file)
}

fn worker_binary(opts: &PiperOptions) -> PathBuf {
    let env = std::env::var("AXON_TTS_WORKER").ok();
    let exe = std::env::current_exe().ok();
    resolve_worker_binary(opts.worker.as_deref(), env.as_deref(), exe.as_deref())
}

/// Parse a worker frame header: magic, status byte, payload length.
/// `Ok((true, n))` = n bytes of WAV follow; `Ok((false, n))` = n bytes of
/// UTF-8 error message follow.
fn parse_frame_header(hdr: &[u8; 9]) -> anyhow::Result<(bool, u32)> {
    if &hdr[..4] != WORKER_FRAME_MAGIC {
        anyhow::bail!("Piper worker sent a corrupt frame (bad magic)");
    }
    let len = u32::from_le_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]);
    if len > WORKER_MAX_FRAME {
        anyhow::bail!("Piper worker sent an oversized frame ({len} bytes)");
    }
    match hdr[4] {
        0 => Ok((true, len)),
        1 => Ok((false, len)),
        b => anyhow::bail!("Piper worker sent an unknown status byte {b}"),
    }
}

fn spawn_worker(
    bin: &Path,
    voice_dir: &Path,
    noise_scale: f32,
    noise_w: f32,
    key: String,
    idle: Duration,
) -> anyhow::Result<TtsWorker> {
    let mut child = Command::new(bin)
        .arg("--stdio")
        .arg("--model-dir")
        .arg(voice_dir)
        // Two synthesis threads — the same CPU budget as before.
        .args(["--threads", "2"])
        .arg("--noise-scale")
        .arg(noise_scale.to_string())
        .arg("--noise-w")
        .arg(noise_w.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // The worker logs load/exit lines to stderr; let them land in the
        // agent's own log stream.
        .stderr(Stdio::inherit())
        // Belt and braces: the worker already exits on stdin EOF, which also
        // covers the agent being SIGKILLed.
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!(
                    "Piper worker binary '{}' not found — build axon-local-tts \
                     (`cargo build --release` in axon-local-tts/) and put it next to the axon \
                     binary, on PATH, or set tts.piper.worker to its full path",
                    bin.display()
                )
            } else {
                anyhow::anyhow!("failed to start Piper worker '{}': {e}", bin.display())
            }
        })?;
    let stdin = child.stdin.take().context("worker stdin")?;
    let stdout = child.stdout.take().context("worker stdout")?;
    Ok(TtsWorker {
        key,
        child,
        stdin,
        stdout,
        last_used: Instant::now(),
        idle,
    })
}

/// One request/response round-trip on a worker's pipes.
async fn worker_round_trip(w: &mut TtsWorker, text: &str, speed: f32) -> anyhow::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(&serde_json::json!({
        "text": text,
        "sid": 0,
        "speed": speed,
    }))?;
    line.push(b'\n');
    w.stdin
        .write_all(&line)
        .await
        .context("write to Piper worker")?;
    w.stdin.flush().await.context("flush Piper worker stdin")?;

    let mut hdr = [0u8; 9];
    w.stdout.read_exact(&mut hdr).await.context(
        "Piper worker exited before answering (voice failed to load? see its log lines)",
    )?;
    let (ok, len) = parse_frame_header(&hdr)?;
    let mut payload = vec![0u8; len as usize];
    w.stdout
        .read_exact(&mut payload)
        .await
        .context("Piper worker closed mid-frame")?;
    if ok {
        Ok(payload)
    } else {
        anyhow::bail!(
            "Piper synthesis failed: {}",
            String::from_utf8_lossy(&payload)
        )
    }
}

/// Where Piper voice models live: one subdirectory per voice, extracted from a
/// sherpa-onnx `tts-models` release tarball (a `*.onnx`, `tokens.txt`, and
/// `espeak-ng-data/` inside each).
fn piper_models_dir() -> PathBuf {
    axon_core::data_dir().join("piper").join("models")
}

/// Locate a voice's engine files inside [`piper_models_dir`]: the directory
/// named `voice`, the single `*.onnx` in it, its `tokens.txt`, and its
/// `espeak-ng-data/`. `None` when the voice is absent or incomplete.
fn piper_voice_files(dir: &Path, voice: &str) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let d = dir.join(voice);
    if !d.is_dir() {
        return None;
    }
    let onnx = std::fs::read_dir(&d)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("onnx"))?;
    let tokens = d.join("tokens.txt");
    let espeak = d.join("espeak-ng-data");
    (tokens.is_file() && espeak.is_dir()).then_some((onnx, tokens, espeak))
}

/// Synthesize via the out-of-process Piper worker (see the module docs for
/// why it is a process). The first sentence of a conversation pays the worker
/// spawn + model load (~1 s); later sentences reuse the warm process (~0.3 s)
/// until [`TTS_IDLE_UNLOAD`] of silence stops it and the OS reclaims every
/// byte. The worker answers with a ready 16-bit mono WAV.
///
/// Any worker failure — crash, timeout, corrupt frame — kills that process so
/// the next request starts a fresh one, and surfaces as an error the caller
/// already treats as "fall through to the hosted voices".
async fn speak_piper(cfg: &TtsConfig, input: &str) -> anyhow::Result<SpeechAudio> {
    let voice = cfg.model.trim().to_string();
    let (_model, _tokens, _espeak) =
        piper_voice_files(&piper_models_dir(), &voice).ok_or_else(|| {
            anyhow::anyhow!(
                "Piper voice '{voice}' not found in {} — download a voice tarball from \
                 https://github.com/k2-fsa/sherpa-onnx/releases/tag/tts-models and extract \
                 it there as its own subdirectory (containing the .onnx, tokens.txt and \
                 espeak-ng-data/)",
                piper_models_dir().display()
            )
        })?;
    let voice_dir = piper_models_dir().join(&voice);

    // Optional voice-character overrides; blank settings keep the model's own
    // baked-in defaults (see PiperOptions).
    let noise_scale = cfg.piper.noise_scale.unwrap_or(0.667);
    let noise_w = cfg.piper.noise_w.unwrap_or(0.8);
    // Piper's length_scale (>1 = slower) is the exact inverse of the engine's
    // per-request `speed`, so pace tuning never restarts the worker.
    let speed = cfg
        .piper
        .length_scale
        .filter(|v| *v > 0.0)
        .map_or(1.0, |v| 1.0 / v);
    let idle = cfg
        .piper
        .idle_secs
        .map_or(TTS_IDLE_UNLOAD, Duration::from_secs);
    let bin = worker_binary(&cfg.piper);
    // Voice, engine-build knobs and binary key the warm worker.
    let key = format!("{}|{voice}|{noise_scale}|{noise_w}", bin.display());

    schedule_idle_unload();
    let mut slot = WORKER.lock().await;
    // A worker that died while idle (OOM-killed, crashed) is replaced up
    // front rather than failing this sentence on a broken pipe.
    let alive = slot
        .as_mut()
        .is_some_and(|w| matches!(w.child.try_wait(), Ok(None)));
    if !alive || slot.as_ref().map(|w| w.key.as_str()) != Some(key.as_str()) {
        if let Some(old) = slot.take() {
            old.shutdown();
        }
        *slot = Some(spawn_worker(
            &bin,
            &voice_dir,
            noise_scale,
            noise_w,
            key,
            idle,
        )?);
    }
    // A disconnected HTTP client can cancel this future mid-frame. Keep the
    // worker out of the reusable slot until its entire reply has been read,
    // or the next sentence could receive an earlier wake acknowledgment.
    let mut w = slot.take().expect("worker just ensured");
    w.idle = idle;
    let reply = worker_round_trip(&mut w, input, speed);
    let result = tokio::time::timeout(WORKER_REPLY_TIMEOUT, reply)
        .await
        .unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "Piper worker took longer than {}s — restarting it",
                WORKER_REPLY_TIMEOUT.as_secs()
            ))
        });
    match result {
        Ok(wav) => {
            w.last_used = Instant::now();
            Ok(SpeechAudio::Buffered {
                content_type: "audio/wav",
                bytes: wav,
            })
        }
        Err(e) => {
            // A synthesis error *message* leaves the pipe in sync, but a
            // timeout or I/O error may not — always start clean next time.
            w.shutdown();
            Err(e)
        }
    }
}

/// Voices installed under `dir`: every subdirectory holding a complete voice
/// (a `*.onnx` plus `tokens.txt`), alphabetical by directory name. Split from
/// [`piper_models_dir`]'s caller so it's testable against a temp directory.
fn piper_voices_in(dir: &Path) -> Vec<ModelChoice> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            if !path.is_dir() || piper_voice_files(dir, path.file_name()?.to_str()?).is_none() {
                return None;
            }
            path.file_name()?.to_str().map(str::to_string)
        })
        .collect();
    ids.sort();
    ids.into_iter()
        .map(|id| ModelChoice { id, label: None })
        .collect()
}

/// Installed Piper voices, for the Settings page's voice picker and the install
/// endpoint's response. A tiny directory scan — always current.
pub fn installed_piper_voices() -> Vec<ModelChoice> {
    piper_voices_in(&piper_models_dir())
}

/// Voice ids become directory names under the Piper models root, so reject
/// anything that could escape it.
pub fn valid_piper_voice_id(id: &str) -> bool {
    let id = id.trim();
    !id.is_empty()
        && id.len() <= 96
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Install a Piper voice from the sherpa-onnx `tts-models` release by running
/// the worker binary's `--install-voice` mode. The worker owns the download +
/// bzip2/tar extraction (the agent deliberately does not link those for this
/// one-off maintenance path), and it already lives beside the agent.
///
/// The id is the catalogue suffix (`en_US-amy-medium`); the worker prefixes
/// `vits-piper-` for the release URL. Returns the refreshed installed list.
pub async fn install_piper_voice(
    settings: &RuntimeSettings,
    id: &str,
) -> anyhow::Result<Vec<ModelChoice>> {
    let id = id.trim();
    if !valid_piper_voice_id(id) {
        anyhow::bail!("voice id may only contain letters, digits, '.', '_' and '-'");
    }
    if piper_voice_files(&piper_models_dir(), id).is_some() {
        return Ok(installed_piper_voices());
    }
    let bin = worker_binary(&piper_options(settings));
    let voices_dir = piper_models_dir();
    let output = tokio::time::timeout(
        Duration::from_secs(600),
        Command::new(&bin)
            .args(["--install-voice", id, "--voices-dir"])
            .arg(&voices_dir)
            .output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("voice install took longer than 10 minutes"))?
    .with_context(|| {
        format!(
            "start Piper worker '{}' for voice install (build axon-local-tts and put it \
             beside the agent, on PATH, or set tts.piper.worker)",
            bin.display()
        )
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr.lines().rev().take(4).collect::<Vec<_>>().join(" | ");
        anyhow::bail!(
            "voice install failed ({}): {}",
            output.status,
            if tail.trim().is_empty() { "no details from worker" } else { tail.trim() }
        );
    }
    Ok(installed_piper_voices())
}

/// First inline audio blob in a `generateContent` response:
/// `candidates[0].content.parts[*].inlineData.{mimeType,data}`. Both camelCase
/// (REST) and snake_case spellings are accepted.
fn find_inline_audio(v: &serde_json::Value) -> Option<(String, String)> {
    let parts = v
        .get("candidates")?
        .get(0)?
        .get("content")?
        .get("parts")?
        .as_array()?;
    for part in parts {
        let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data")) else {
            continue;
        };
        let mime = inline
            .get("mimeType")
            .or_else(|| inline.get("mime_type"))
            .and_then(|m| m.as_str())
            .unwrap_or("");
        if let Some(data) = inline.get("data").and_then(|d| d.as_str()) {
            return Some((mime.to_string(), data.to_string()));
        }
    }
    None
}

/// Sample rate from a Gemini audio mimeType like
/// `audio/L16;codec=pcm;rate=24000`.
fn pcm_rate_from_mime(mime: &str) -> Option<u32> {
    mime.split(';')
        .find_map(|p| p.trim().strip_prefix("rate="))
        .and_then(|r| r.parse().ok())
}

/// Wrap raw 16-bit little-endian PCM in a canonical 44-byte WAV header.
fn wav_from_pcm16(pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let byte_rate = sample_rate * u32::from(channels) * 2;
    let block_align = channels * 2;
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

/// True when a model id looks like a text-to-speech model. Mirror image of
/// `stt::looks_like_stt_model`: transcription ids are explicitly excluded so
/// `whisper-large-v3` never lands in a TTS dropdown, then we match the naming
/// conventions of the OpenAI-compatible hosts we know (tts-1, gpt-4o-mini-tts,
/// playai-tts, speecht5, …).
fn looks_like_tts_model(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    if [
        "whisper",
        "transcribe",
        "speech-to-text",
        "-stt",
        "-asr",
        "voxtral",
        "parakeet",
        "canary",
    ]
    .iter()
    .any(|k| id.contains(k))
    {
        return false;
    }
    ["tts", "text-to-speech", "speech"]
        .iter()
        .any(|k| id.contains(k))
}

/// Filter a provider catalogue down to TTS-capable models. When the heuristic
/// recognizes nothing (an unknown platform's naming scheme), the full list is
/// returned instead — a long dropdown beats an empty one.
fn filter_tts_models(all: Vec<ModelChoice>) -> Vec<ModelChoice> {
    let filtered: Vec<ModelChoice> = all
        .iter()
        .filter(|c| looks_like_tts_model(&c.id))
        .cloned()
        .collect();
    if filtered.is_empty() {
        all
    } else {
        filtered
    }
}

/// Fetch the speech models a host exposes: `GET {base_url}/models` filtered to
/// TTS-looking ids. Used by the Settings dropdown's live fallback and the
/// daily prefetch sweep.
pub async fn list_tts_models(base_url: &str, api_key: &str) -> anyhow::Result<Vec<ModelChoice>> {
    if is_piper(base_url) {
        return Ok(piper_voices_in(&piper_models_dir()));
    }
    // ElevenLabs answers with a bare array and its own capability flag, so it
    // never goes through the OpenAI-compat listing or the name heuristic below.
    if is_elevenlabs(base_url) {
        return crate::providers::list::list_elevenlabs_models(base_url, api_key).await;
    }
    // Google's native root serves no OpenAI-shaped catalogue; its compat layer
    // at {root}/openai does, so Gemini listings go through there whichever
    // Google URL the user pasted.
    let list_url = match gemini_native_root(base_url) {
        Some(root) => format!("{}/openai", root),
        None => base_url.to_string(),
    };
    let all = crate::providers::list_available_models("openai", Some(&list_url), api_key).await?;
    Ok(filter_tts_models(all))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(id: &str) -> ModelChoice {
        ModelChoice {
            id: id.into(),
            label: None,
        }
    }

    // ElevenLabs' status codes do not mean what a generic classifier assumes,
    // and the cost of getting it wrong is asymmetric: read a spent character
    // quota as a bad credential and Homeostasis auto-disable retires a key that
    // would have recovered at the next billing reset.
    #[test]
    fn unspeakable_replies_are_recognized_before_routing() {
        // Each of these strips to nothing — and must be told apart from a model
        // failure, or the router parks a healthy key over a bad payload.
        for empty in ["https://example.com", "🎉🎉🎉", "**_~_**"] {
            assert!(
                !has_speakable_text(empty),
                "{empty:?} should be unspeakable"
            );
        }
        // A pure code block is not silent: the listener is told "Code block
        // omitted." instead (mirrored in ChatPage.vue's plainTextForSpeech),
        // so the reply counts as speakable.
        assert!(has_speakable_text("```rust\nfn main() {}\n```"));
        assert!(has_speakable_text("Hello **there**."));
        assert!(has_speakable_text("See https://example.com for the docs"));
    }

    #[test]
    fn elevenlabs_quota_exhaustion_is_not_a_bad_key() {
        // Verbatim shape of their 401 when the character allowance is gone.
        let err = "speech synthesis failed (401 Unauthorized): {\"detail\":{\"status\":\"quota_exceeded\",\"message\":\"You have 12 characters remaining\"}}";
        assert_eq!(
            elevenlabs_failure_kind(err),
            ElevenLabsFailure::QuotaExceeded
        );
    }

    #[test]
    fn elevenlabs_concurrency_and_congestion_are_transient() {
        for err in [
            "speech synthesis failed (429 Too Many Requests): {\"detail\":{\"status\":\"too_many_concurrent_requests\"}}",
            "speech synthesis failed (429 Too Many Requests): {\"detail\":{\"status\":\"system_busy\"}}",
        ] {
            assert_eq!(
                elevenlabs_failure_kind(err),
                ElevenLabsFailure::Transient,
                "{err}"
            );
        }
    }

    #[test]
    fn ordinary_failures_are_left_to_the_generic_path() {
        // A genuinely invalid key must NOT be mistaken for a spent quota, or a
        // typo'd credential would be retried once a day forever.
        assert_eq!(
            elevenlabs_failure_kind(
                "speech synthesis failed (401 Unauthorized): {\"detail\":{\"status\":\"invalid_api_key\"}}"
            ),
            ElevenLabsFailure::Other
        );
        assert_eq!(
            elevenlabs_failure_kind(
                "speech synthesis failed (404 Not Found): voice does not exist"
            ),
            ElevenLabsFailure::Other
        );
    }

    #[test]
    fn elevenlabs_detected_on_default_and_regional_hosts() {
        assert!(is_elevenlabs("https://api.elevenlabs.io/v1"));
        assert!(is_elevenlabs("https://api.eu.residency.elevenlabs.io/v1"));
        assert!(!is_elevenlabs("https://api.groq.com/openai/v1"));
        assert!(!is_elevenlabs("piper"));
    }

    #[test]
    fn tts_filter_keeps_speech_models_and_drops_stt() {
        // A realistic mixed catalogue: chat models, whisper, and TTS.
        let all = vec![
            choice("llama-3.3-70b-versatile"),
            choice("whisper-large-v3-turbo"),
            choice("playai-tts"),
            choice("playai-tts-arabic"),
            choice("gpt-4o-mini-tts"),
            choice("tts-1-hd"),
            choice("gpt-4o-mini-transcribe"),
        ];
        let got = filter_tts_models(all);
        let ids: Vec<&str> = got.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "playai-tts",
                "playai-tts-arabic",
                "gpt-4o-mini-tts",
                "tts-1-hd"
            ]
        );
    }

    #[test]
    fn tts_filter_falls_back_to_full_list_when_nothing_matches() {
        let all = vec![choice("acme-audio-1"), choice("acme-audio-2")];
        assert_eq!(filter_tts_models(all).len(), 2);
    }

    #[test]
    fn tts_filter_keeps_gemini_speech_models() {
        let all = vec![
            choice("models/gemini-2.0-flash"),
            choice("models/gemini-2.5-flash-preview-tts"),
            choice("models/gemini-2.5-pro-preview-tts"),
        ];
        let ids: Vec<String> = filter_tts_models(all).into_iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            vec![
                "models/gemini-2.5-flash-preview-tts",
                "models/gemini-2.5-pro-preview-tts"
            ]
        );
    }

    #[test]
    fn gemini_root_detected_from_any_google_url_shape() {
        for url in [
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "https://generativelanguage.googleapis.com/v1beta",
            "https://generativelanguage.googleapis.com",
        ] {
            assert_eq!(
                gemini_native_root(url).as_deref(),
                Some("https://generativelanguage.googleapis.com/v1beta"),
                "for {url}"
            );
        }
        assert_eq!(gemini_native_root("https://api.groq.com/openai/v1"), None);
        assert_eq!(gemini_native_root("https://api.openai.com/v1"), None);
    }

    #[test]
    fn inline_audio_extracted_from_gemini_response() {
        let resp = serde_json::json!({
            "candidates": [{"content": {"parts": [
                {"text": "ignored preamble"},
                {"inlineData": {"mimeType": "audio/L16;codec=pcm;rate=24000", "data": "AAEC"}}
            ]}}]
        });
        let (mime, data) = find_inline_audio(&resp).expect("audio part");
        assert_eq!(mime, "audio/L16;codec=pcm;rate=24000");
        assert_eq!(data, "AAEC");
        assert_eq!(pcm_rate_from_mime(&mime), Some(24_000));
        assert_eq!(pcm_rate_from_mime("audio/mpeg"), None);
        assert_eq!(
            find_inline_audio(&serde_json::json!({"candidates": []})),
            None
        );
    }

    #[test]
    fn wav_wrapper_writes_canonical_header() {
        let pcm = [0u8; 480]; // 10ms of 24kHz mono s16le
        let wav = wav_from_pcm16(&pcm, 24_000, 1);
        assert_eq!(wav.len(), 44 + 480);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24_000);
        // byte rate = rate * channels * 2
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 48_000);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 480);
    }

    #[test]
    fn piper_sentinel_is_case_and_whitespace_insensitive() {
        assert!(is_piper("piper"));
        assert!(is_piper("  Piper  "));
        assert!(is_piper("PIPER"));
        assert!(!is_piper("https://api.groq.com/openai/v1"));
        assert!(!is_piper(""));
    }

    #[test]
    fn piper_voices_lists_only_complete_voice_dirs() {
        let dir = std::env::temp_dir().join(format!(
            "axon-piper-voices-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // Complete voice: model + tokens + espeak data, as a sherpa-onnx
        // tts-models tarball extracts.
        let good = dir.join("en_US-lessac-medium");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("model.onnx"), b"fake").unwrap();
        std::fs::write(good.join("tokens.txt"), b"fake").unwrap();
        std::fs::create_dir_all(good.join("espeak-ng-data")).unwrap();
        // Voice dir with no tokens — extraction interrupted, must be excluded.
        let partial = dir.join("en_US-amy-medium");
        std::fs::create_dir_all(&partial).unwrap();
        std::fs::write(partial.join("model.onnx"), b"fake").unwrap();
        // Unrelated file and subdirectory — must be ignored.
        std::fs::write(dir.join("README.txt"), b"notes").unwrap();
        std::fs::create_dir_all(dir.join("empty-dir")).unwrap();

        let voices = piper_voices_in(&dir);
        let ids: Vec<&str> = voices.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["en_US-lessac-medium"]);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn piper_voices_empty_when_dir_missing() {
        let dir = std::env::temp_dir().join("axon-piper-voices-does-not-exist");
        assert!(piper_voices_in(&dir).is_empty());
    }

    #[test]
    fn piper_voice_pick_prefers_explicit_then_settings_then_first() {
        let installed = vec![
            "en_US-amy-medium".to_string(),
            "en_US-hfc_female-medium".to_string(),
        ];
        assert_eq!(
            pick_piper_voice("en_US-hfc_female-medium", "en_US-amy-medium", &installed),
            Some("en_US-hfc_female-medium".to_string())
        );
        assert_eq!(
            pick_piper_voice("", "en_US-amy-medium", &installed),
            Some("en_US-amy-medium".to_string())
        );
        assert_eq!(
            pick_piper_voice("", "", &installed),
            Some("en_US-amy-medium".to_string())
        );
        // A stale pick (voice uninstalled since it was saved) falls through.
        assert_eq!(
            pick_piper_voice("gone-voice", "", &installed),
            Some("en_US-amy-medium".to_string())
        );
        assert_eq!(pick_piper_voice("", "", &[]), None);
    }

    #[test]
    fn piper_install_ids_cannot_escape_the_models_dir() {
        assert!(valid_piper_voice_id("en_US-amy-medium"));
        for bad in ["", "../x", "a/b", "a\\b", ".hidden", "a b"] {
            assert!(!valid_piper_voice_id(bad), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn idle_worker_stops_after_the_quiet_window() {
        let now = Instant::now();
        let idle = TTS_IDLE_UNLOAD;
        assert!(!idle_expired(
            now,
            now + idle - Duration::from_secs(1),
            idle
        ));
        assert!(idle_expired(now, now + idle, idle));
        assert!(idle_expired(now, now + idle + Duration::from_secs(1), idle));
    }

    #[test]
    fn worker_frame_headers_parse_and_reject_garbage() {
        let mut ok = *b"AXTS\0\0\0\0\0";
        ok[5..9].copy_from_slice(&1234u32.to_le_bytes());
        assert_eq!(parse_frame_header(&ok).unwrap(), (true, 1234));

        let mut err = ok;
        err[4] = 1;
        assert_eq!(parse_frame_header(&err).unwrap(), (false, 1234));

        // A stray line a native lib printed to stdout must not be read as a
        // length.
        assert!(parse_frame_header(b"[espeak] ").is_err());
        let mut bad_status = ok;
        bad_status[4] = 7;
        assert!(parse_frame_header(&bad_status).is_err());
        let mut huge = ok;
        huge[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_frame_header(&huge).is_err());
    }

    #[test]
    fn worker_binary_resolution_order() {
        let exe_name = format!("{WORKER_BIN}{}", std::env::consts::EXE_SUFFIX);
        // Explicit setting wins over everything.
        assert_eq!(
            resolve_worker_binary(Some("/opt/tts/w"), Some("/env/w"), None),
            PathBuf::from("/opt/tts/w")
        );
        // Blank setting falls through to the env var.
        assert_eq!(
            resolve_worker_binary(Some("  "), Some("/env/w"), None),
            PathBuf::from("/env/w")
        );
        // A sibling of the agent binary is used only when it exists.
        let dir = std::env::temp_dir().join(format!("axon-worker-bin-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let agent = dir.join("axon");
        assert_eq!(
            resolve_worker_binary(None, None, Some(&agent)),
            PathBuf::from(&exe_name)
        );
        std::fs::write(dir.join(&exe_name), b"").unwrap();
        assert_eq!(
            resolve_worker_binary(None, None, Some(&agent)),
            dir.join(&exe_name)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    // Full engine run: needs a voice installed under the data dir
    // (deploy/setup-piper.sh) and the axon-local-tts worker binary reachable
    // (next to the test binary, on PATH, or via AXON_TTS_WORKER), so opt-in
    // via `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn piper_synthesizes_real_audio_through_the_warm_worker() {
        let Some(voice) = piper_voices_in(&piper_models_dir()).into_iter().next() else {
            panic!("no Piper voice installed — run deploy/setup-piper.sh first");
        };
        let cfg = TtsConfig {
            base_url: PIPER_SENTINEL.to_string(),
            model: voice.id,
            voice: String::new(),
            api_key: String::new(),
            piper: PiperOptions::default(),
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let audio = rt.block_on(speak_piper(&cfg, "Axon speaks."));
        let SpeechAudio::Buffered {
            content_type,
            bytes,
        } = audio.unwrap()
        else {
            panic!("piper must return buffered audio");
        };
        assert_eq!(content_type, "audio/wav");
        // RIFF header + at least a few thousand PCM samples of real speech.
        assert!(
            bytes.len() > 8000,
            "wav suspiciously small: {}",
            bytes.len()
        );
        assert_eq!(&bytes[..4], b"RIFF");
        // Second call reuses the warm worker and must still work.
        assert!(rt.block_on(speak_piper(&cfg, "Warm.")).is_ok());
    }

    #[test]
    fn speech_text_drops_markdown_syntax() {
        assert_eq!(
            plain_text_for_speech("**Bold** and _italic_ and `code`."),
            "Bold and italic and code."
        );
        assert_eq!(
            plain_text_for_speech("See [the docs](https://example.com/very/long/url) here."),
            "See the docs here."
        );
        assert_eq!(
            plain_text_for_speech("# Heading\n\n- item one\n- item two"),
            "Heading item one. item two."
        );
        assert_eq!(
            plain_text_for_speech("Before\n```rust\nlet x = 1;\n```\nAfter"),
            "Before Code block omitted. After."
        );
        // An unclosed fence (streamed chunk cut mid-block) loses the backticks.
        assert_eq!(
            plain_text_for_speech("Look:\n```python\nprint('hi')"),
            "Look: python print('hi')."
        );
        assert_eq!(
            plain_text_for_speech("![alt text](img.png) caption"),
            "caption."
        );
        // Plain prose — including dashboard-prestripped text — is untouched.
        assert_eq!(
            plain_text_for_speech("Already plain, 3 plus 4 is 7."),
            "Already plain, 3 plus 4 is 7."
        );
        // Nothing but markup melts to empty -> speak() bails, caller falls back.
        assert_eq!(plain_text_for_speech("***"), "");
    }

    #[test]
    fn speech_text_strips_unspeakable_noise() {
        // The <…> address a mail client wraps is dropped; the sender name stays.
        assert_eq!(
            plain_text_for_speech(
                "From \"Curiosity Stream\" <no-reply@hello.curiositystream.com> with the subject"
            ),
            "From \"Curiosity Stream\" with the subject."
        );
        // Bare email addresses are dropped too.
        assert_eq!(
            plain_text_for_speech("Reply to alice.smith@example.co.uk today"),
            "Reply to today."
        );
        // Bare URLs are dropped (markdown links keep their visible text, tested above).
        assert_eq!(
            plain_text_for_speech("Open https://example.com/very/long/path now"),
            "Open now."
        );
        // Emoji and pictographs are stripped, surrounding words kept.
        assert_eq!(plain_text_for_speech("Deal 🍿 today ✅"), "Deal today.");
        assert_eq!(
            plain_text_for_speech("Verified 📞 supplier"),
            "Verified supplier."
        );
        // RFC-2822 timezone tail goes; the human-readable date is untouched.
        assert_eq!(
            plain_text_for_speech("on Sun, 19 Jul 2026 15:40:19 +0000 (PDT)"),
            "on Sun, 19 Jul 2026 15:40:19."
        );
        // A real acronym in parentheses is NOT mistaken for a timezone.
        assert_eq!(
            plain_text_for_speech("A report from (NASA) today"),
            "A report from (NASA) today."
        );
        // List bullets are dropped, but each item gets a sentence ending so a
        // voice pauses between them instead of reading one run-on.
        assert_eq!(
            plain_text_for_speech("- item one\n- item two"),
            "item one. item two."
        );
        assert_eq!(
            plain_text_for_speech("- An IP address in China"),
            "An IP address in China."
        );
        // Already-punctuated items don't get a second stop.
        assert_eq!(
            plain_text_for_speech("- One.\n- Two?"),
            "One. Two?"
        );
        // A trailing address is removed before the stop is added, so the
        // item doesn't end in a stray period after a blank.
        assert_eq!(
            plain_text_for_speech("- Contact alice@example.com"),
            "Contact."
        );
    }

    #[test]
    fn piper_override_parsing() {
        // Blank / whitespace → None: keep the model's own default flag.
        assert_eq!(parse_piper_f32(""), None);
        assert_eq!(parse_piper_f32("   "), None);
        // Valid numbers pass through (trimmed).
        assert_eq!(parse_piper_f32("1.08"), Some(1.08));
        assert_eq!(parse_piper_f32("  0.7 "), Some(0.7));
        assert_eq!(parse_piper_f32("0"), Some(0.0));
        // Garbage and out-of-range values are rejected, not passed to piper.
        assert_eq!(parse_piper_f32("fast"), None);
        assert_eq!(parse_piper_f32("-1"), None);
        assert_eq!(parse_piper_f32("inf"), None);
        assert_eq!(parse_piper_f32("NaN"), None);
    }

    #[test]
    fn input_clamps_on_char_boundary() {
        // Multi-byte chars near the cut must not panic or split.
        let long = "héllo ".repeat(2000); // 12000 chars
        let clamped = clamp_input(&long);
        assert_eq!(clamped.chars().count(), MAX_TTS_CHARS);
        // Short input passes through untouched.
        assert_eq!(clamp_input("hi"), "hi");
    }

    #[test]
    fn default_voices_cover_known_hosts_and_vary_by_model_family() {
        // Groq's voice names differ per model family — playai vs orpheus.
        assert_eq!(
            default_voice("https://api.groq.com/openai/v1", "playai-tts"),
            Some("Arista-PlayAI")
        );
        assert_eq!(
            default_voice(
                "https://api.groq.com/openai/v1",
                "canopylabs/orpheus-v1-english"
            ),
            Some("autumn")
        );
        assert_eq!(
            default_voice("https://api.openai.com/v1", "gpt-4o-mini-tts"),
            Some("nova")
        );
        assert_eq!(
            default_voice(
                "https://generativelanguage.googleapis.com/v1beta/openai",
                "gemini-2.5-flash-preview-tts"
            ),
            Some("Kore")
        );
        assert_eq!(
            default_voice("https://api.elevenlabs.io/v1", "eleven_multilingual_v2"),
            Some("21m00Tcm4TlvDq8ikWAM")
        );
        // Unknown host: no guess — the OpenAI path omits the field instead.
        assert_eq!(
            default_voice("https://self-hosted.example.com/v1", "voice-x"),
            None
        );
    }

    #[test]
    fn deepgram_speak_url_does_not_double_the_api_version() {
        // A row's base_url already ends in /v1 — the Speak route is versioned
        // itself, so this used to become /v1/v1/speak and 404.
        assert_eq!(
            deepgram_speak_url("https://api.deepgram.com/v1", "aura-2-thalia-en"),
            "https://api.deepgram.com/v1/speak?model=aura-2-thalia-en&encoding=mp3&bit_rate=48000"
        );
        assert_eq!(
            deepgram_speak_url("https://api.deepgram.com/v1/", "aura-2-thalia-en"),
            "https://api.deepgram.com/v1/speak?model=aura-2-thalia-en&encoding=mp3&bit_rate=48000"
        );
        // A bare host is accepted too.
        assert_eq!(
            deepgram_speak_url("https://api.deepgram.com", "aura-athena-en"),
            "https://api.deepgram.com/v1/speak?model=aura-athena-en&encoding=mp3&bit_rate=48000"
        );
        // Flux voices live on the v2 route, not under v1.
        assert_eq!(
            deepgram_speak_url("https://api.deepgram.com/v1", "flux-haley-en"),
            "https://api.deepgram.com/v2/speak?model=flux-haley-en&encoding=mp3"
        );
    }

    #[test]
    fn groq_orpheus_gets_wav_everything_else_mp3() {
        assert_eq!(
            response_format_for(
                "https://api.groq.com/openai/v1",
                "canopylabs/orpheus-v1-english"
            ),
            "wav"
        );
        assert_eq!(
            response_format_for("https://api.groq.com/openai/v1", "playai-tts"),
            "mp3"
        );
        assert_eq!(
            response_format_for("https://api.openai.com/v1", "tts-1"),
            "mp3"
        );
        assert_eq!(response_format_for("https://self.host/v1", "any"), "mp3");
    }
}
