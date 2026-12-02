//! Shared speech-to-text: one OpenAI-compatible `/audio/transcriptions` client
//! used by every voice-input surface — the dashboard chat microphone
//! (`dashboard::api::audio`) and the messaging gateways (Telegram voice notes,
//! Slack audio clips). Configured via the `stt.*` settings:
//!   * Groq   — https://api.groq.com/openai/v1 + whisper-large-v3-turbo
//!   * OpenAI — https://api.openai.com/v1 + gpt-4o-mini-transcribe / whisper-1
//!
//! Also owns the STT model listing that feeds the Settings page `stt.model`
//! dropdown: `GET {base_url}/models` filtered down to transcription-capable
//! ids, cached in `provider_model_cache` under the provider key `"stt"`.

use crate::config::RuntimeSettings;
use crate::providers::ModelChoice;
use anyhow::Context;
use once_cell::sync::Lazy;
use serde_json::Value;

/// Whisper-style endpoints cap uploads at 25 MB; reject earlier with a clear
/// message instead of relaying an opaque provider 413.
pub const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;

/// Cache key under which STT catalogues live in `provider_model_cache`. A
/// synthetic provider name — never a real chat provider, so the ModelsPage
/// dropdowns and the STT dropdown can share the table without collisions.
pub const STT_CACHE_PROVIDER: &str = "stt";

// Separate client from the streaming chat client: transcription is a single
// blocking upload whose latency scales with clip length, so it gets its own
// generous-but-bounded timeout.
static HTTP_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .user_agent("axon-agent/1.0")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .expect("build STT HTTP client")
});

/// Resolved `stt.*` settings. `None` from [`config_from_settings`] means voice
/// input is not configured (no base URL or no model).
#[derive(Debug, Clone)]
pub struct SttConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub language: String,
}

/// Read and `${VAR}`-resolve the `stt.*` settings. Returns `None` when
/// `stt.base_url` or `stt.model` is blank — callers treat that as "voice input
/// disabled" and keep their non-voice behavior.
pub fn config_from_settings(settings: &RuntimeSettings) -> Option<SttConfig> {
    let base_url = settings.resolve(&settings.get_str("stt.base_url", ""));
    let base_url = base_url.trim().trim_end_matches('/').to_string();
    let model = settings.resolve(&settings.get_str("stt.model", ""));
    let model = model.trim().to_string();
    if base_url.is_empty() || model.is_empty() {
        return None;
    }
    let api_key = settings.resolve(&settings.get_str("stt.api_key", ""));
    let language = settings.resolve(&settings.get_str("stt.language", ""));
    Some(SttConfig {
        base_url,
        model,
        api_key: api_key.trim().to_string(),
        language: language.trim().to_string(),
    })
}

/// Pull the transcript out of a `/audio/transcriptions` JSON response
/// (`{"text": …}` — same shape across OpenAI, Groq, and other compat hosts).
fn extract_transcript(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .get("text")?
        .as_str()
        .map(|s| s.trim().to_string())
}

/// Stock phrases Whisper-family models emit when handed silence or near-silence.
/// The training corpus was largely video captions, so a clip with no speech in
/// it decodes to whatever ends a video: a thank-you, a subscribe plug, or a
/// subtitle credit. "Thank you." is by far the most common, and on an always-on
/// mic it arrives constantly.
///
/// Compared against the WHOLE normalized transcript only — never a substring —
/// so a real sentence that happens to contain "thank you" is untouched. The
/// cost of dropping a genuine one-word "thank you" is nothing; the cost of
/// keeping a hallucinated one is a full agent run against words nobody said.
const SILENCE_ARTIFACTS: &[&str] = &[
    "you",
    "thank you",
    "thanks",
    "thank you very much",
    "thank you so much",
    "thanks a lot",
    "thank you for watching",
    "thanks for watching",
    "thank you for watching this video",
    "thanks for watching this video",
    "please subscribe",
    "subscribe to my channel",
    "like and subscribe",
    "dont forget to subscribe",
    "bye",
    "bye bye",
    "goodbye",
    "the end",
    "blank audio",
    "subtitles by the amaraorg community",
    "subtitles by the amara org community",
    "transcription by castingwords",
];

/// Lowercase, drop everything that isn't a letter/digit/space, collapse runs of
/// whitespace. Turns "Thank you.", "THANK YOU!!", and " thank  you " into the
/// same key, and reduces a pure-punctuation transcript ("...") to empty.
fn normalize_artifact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_was_space = true; // leading whitespace never emits
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            last_was_space = false;
        } else if !last_was_space {
            out.push(' ');
            last_was_space = true;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Non-speech events the model describes instead of transcribing, when the clip
/// has no words in it. Matched against the inside of a wrapped tag only.
const NON_SPEECH_TAGS: &[&str] = &[
    "music",
    "silence",
    "silent",
    "applause",
    "laughter",
    "laughs",
    "laughing",
    "noise",
    "blank audio",
    "blankaudio",
    "inaudible",
    "unintelligible",
    "no speech",
    "no audio",
    "sound",
    "sounds",
    "beep",
    "static",
    "coughing",
    "coughs",
    "sighs",
    "breathing",
    "wind",
    "clicking",
];

/// True when `trimmed` is wholly wrapped in `[]`, `()` or `**` and the inside
/// names a non-speech event: "[Music]", "(upbeat music)", "[BLANK_AUDIO]",
/// "*silence*".
///
/// Deliberately checks the inner text against [`NON_SPEECH_TAGS`] rather than
/// dropping anything that happens to be wrapped — a transcript like
/// "*turn on the lights*" is speech that merely arrived with stray delimiters,
/// and matching on the wrapper alone would silently discard the command.
fn is_non_speech_tag(trimmed: &str) -> bool {
    // The length guard matters for a lone "*", where the opening and closing
    // test match the same byte and the inner slice would invert.
    let wrapped = trimmed.len() >= 2
        && ((trimmed.starts_with('[') && trimmed.ends_with(']'))
            || (trimmed.starts_with('(') && trimmed.ends_with(')'))
            || (trimmed.starts_with('*') && trimmed.ends_with('*')));
    if !wrapped {
        return false;
    }
    // A second opener inside means the tag is a prefix on real speech
    // ("[Music] turn on the lights"), which must survive.
    let inner = &trimmed[1..trimmed.len() - 1];
    if inner.contains(['[', '(']) {
        return false;
    }
    let inner = normalize_artifact(inner);
    // `ends_with` catches the qualified forms — "upbeat music", "soft music".
    NON_SPEECH_TAGS
        .iter()
        .any(|t| inner == *t || inner.ends_with(&format!(" {t}")))
}

/// True when a transcript is a silence hallucination rather than speech:
/// nothing but punctuation, a non-speech caption tag, or one of
/// [`SILENCE_ARTIFACTS`] standing alone.
fn is_silence_artifact(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if is_non_speech_tag(trimmed) {
        return true;
    }
    let normalized = normalize_artifact(trimmed);
    normalized.is_empty() || SILENCE_ARTIFACTS.contains(&normalized.as_str())
}

/// True when voice input has *any* configuration: a `role = "stt"` router pool
/// or the `stt.*` settings. Callers gate on this to keep their pre-voice
/// behavior when nothing is set up at all.
pub async fn configured(settings: &RuntimeSettings, router: &crate::router::SharedRouter) -> bool {
    resolved_config(settings, router).await.is_some() || crate::router::has_stt_pool(router).await
}

/// Resolve the `stt.*` settings into a config. When `stt.model` names a
/// `role = "stt"` pool model, that row's own connection details apply — the
/// Settings dropdown lists pool names so a selection needs no base_url/key
/// typing. Otherwise the literal `stt.base_url` / `stt.api_key` fields are
/// used, exactly as before the pool existed. A named row whose key does not
/// resolve (`${VAR}` still literal) is skipped — sending the placeholder as a
/// credential just earns a provider 401.
pub async fn resolved_config(
    settings: &RuntimeSettings,
    router: &crate::router::SharedRouter,
) -> Option<SttConfig> {
    let model = settings.resolve(&settings.get_str("stt.model", ""));
    if let Some(m) =
        crate::router::pool_model_by_name(router, crate::router::STT_ROLE, &model).await
    {
        let key = settings.resolve(&m.api_key);
        let k = key.trim();
        if !k.is_empty() && !(k.starts_with("${") && k.ends_with('}')) {
            return Some(crate::router::stt_config_for(
                &m,
                m.model_id.split(',').next().unwrap_or("").trim(),
                &key,
                settings,
            ));
        }
    }
    config_from_settings(settings)
}

/// Transcribe through the router's `role = "stt"` pool (failover across
/// keys/models, same health bookkeeping as chat), falling back to the `stt.*`
/// settings when no pool model exists or the whole pool failed. The single
/// entry point every voice-input surface calls.
pub async fn transcribe_routed(
    router: &crate::router::SharedRouter,
    settings: &RuntimeSettings,
    bytes: Vec<u8>,
    filename: &str,
    mime: &str,
) -> anyhow::Result<String> {
    match crate::router::transcribe_with_router(router, settings, bytes.clone(), filename, mime)
        .await
    {
        Ok(Some(text)) => return Ok(text),
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(
                "STT pool could not serve this clip, trying stt.* settings: {:#}",
                e
            )
        }
    }
    let Some(cfg) = resolved_config(settings, router).await else {
        anyhow::bail!(
            "Speech-to-text is not configured — add a model with role \"stt\" on the Models page \
             (e.g. Groq whisper-large-v3-turbo), or set stt.base_url and stt.model under \
             Settings → Voice Input."
        );
    };
    transcribe(&cfg, bytes, filename, mime).await
}

/// POST one audio clip and return the transcript. Two shapes behind one entry
/// point: Whisper-style OpenAI-compatible hosts take a multipart upload to
/// `/audio/transcriptions`, Deepgram takes raw bytes on its own `/listen` API
/// with `Token` auth. The silence-artifact filter applies to both.
pub async fn transcribe(
    cfg: &SttConfig,
    bytes: Vec<u8>,
    filename: &str,
    mime: &str,
) -> anyhow::Result<String> {
    if bytes.is_empty() {
        anyhow::bail!("no audio data");
    }
    if bytes.len() > MAX_AUDIO_BYTES {
        anyhow::bail!(
            "recording too large ({} MB) — transcription endpoints accept up to 25 MB",
            bytes.len() / (1024 * 1024)
        );
    }

    let text = if crate::providers::is_deepgram(&cfg.base_url) {
        transcribe_deepgram(cfg, &bytes, mime).await?
    } else {
        transcribe_compat(cfg, bytes, filename, mime).await?
    };

    // Silence in, stock phrase out — drop it rather than hand every caller a
    // sentence nobody spoke. Empty is already every caller's "no speech" path
    // (dashboard toast, Telegram/Slack skip), so this needs no new signalling.
    if is_silence_artifact(&text) {
        tracing::debug!("STT dropped silence artifact: {:?}", text);
        return Ok(String::new());
    }
    Ok(text)
}

/// The OpenAI-compatible path: multipart `POST {base_url}/audio/transcriptions`.
/// `filename`'s extension is how Whisper-style endpoints detect the container;
/// `mime` is a bonus hint attached only when it parses as valid.
async fn transcribe_compat(
    cfg: &SttConfig,
    bytes: Vec<u8>,
    filename: &str,
    mime: &str,
) -> anyhow::Result<String> {
    let mime_ok = mime.parse::<mime_guess::mime::Mime>().is_ok();
    let mut part = reqwest::multipart::Part::bytes(bytes).file_name(filename.to_string());
    if mime_ok {
        part = part.mime_str(mime).expect("mime validated above");
    }
    let mut form = reqwest::multipart::Form::new()
        .part("file", part)
        .text("model", cfg.model.clone())
        .text("response_format", "json")
        // Greedy decoding. Whisper's default temperature-fallback ladder kicks
        // in exactly on the low-confidence audio we care about (silence, distant
        // speech) and re-rolls until something decodes — which is how a silent
        // clip becomes "Thank you.". Pinning it to 0 makes the artifact both
        // rarer and deterministic enough for the filter below to catch.
        .text("temperature", "0");
    if !cfg.language.is_empty() {
        form = form.text("language", cfg.language.clone());
    }

    let url = format!("{}/audio/transcriptions", cfg.base_url);
    let mut req = HTTP_CLIENT.post(&url).multipart(form);
    if !cfg.api_key.is_empty() {
        req = req.header("Authorization", format!("Bearer {}", cfg.api_key));
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("transcription request to {}", url))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let snippet: String = body.chars().take(300).collect();
        anyhow::bail!("transcription failed ({}): {}", status, snippet);
    }
    extract_transcript(&body).ok_or_else(|| {
        anyhow::anyhow!(
            "unexpected transcription response shape: {}",
            body.chars().take(200).collect::<String>()
        )
    })
}

/// Deepgram's native Listen API: raw audio bytes with the container as
/// `Content-Type` (no multipart), model and language in the query string, and
/// API keys under the `Token` scheme — not `Bearer`. `smart_format` adds the
/// punctuation and formatting the OpenAI path gets by default.
async fn transcribe_deepgram(cfg: &SttConfig, bytes: &[u8], mime: &str) -> anyhow::Result<String> {
    // Strip codec parameters ("audio/webm;codecs=opus" → "audio/webm") —
    // Deepgram wants the bare container type.
    let container = mime.split(';').next().unwrap_or("").trim();
    let container = if container.is_empty() {
        "audio/webm"
    } else {
        container
    };
    let mut url = format!("{}/listen?smart_format=true", cfg.base_url);
    if !cfg.model.is_empty() {
        url.push_str(&format!("&model={}", cfg.model));
    }
    if !cfg.language.is_empty() {
        url.push_str(&format!("&language={}", cfg.language));
    }
    let resp = HTTP_CLIENT
        .post(&url)
        .header("Authorization", format!("Token {}", cfg.api_key))
        .header("Content-Type", container)
        .body(bytes.to_vec())
        .send()
        .await
        .with_context(|| format!("transcription request to {}", url))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let snippet: String = body.chars().take(300).collect();
        anyhow::bail!("transcription failed ({}): {}", status, snippet);
    }
    extract_deepgram_transcript(&body).ok_or_else(|| {
        anyhow::anyhow!(
            "unexpected Deepgram response shape: {}",
            body.chars().take(200).collect::<String>()
        )
    })
}

/// The transcript Deepgram answers with:
/// `results.channels[0].alternatives[0].transcript`.
fn extract_deepgram_transcript(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .pointer("/results/channels/0/alternatives/0/transcript")?
        .as_str()
        .map(|s| s.trim().to_string())
}

/// True when a model id looks like a speech-to-text model. Heuristic over the
/// naming conventions of the OpenAI-compatible hosts we know (whisper-*,
/// *-transcribe, distil-whisper, voxtral, parakeet, canary, …); TTS ids are
/// explicitly excluded so `playai-tts` and friends never land in an STT
/// dropdown. Also used by the router to keep an untagged whisper row out of
/// the chat pools (chat providers like Groq host both, so there is no provider
/// signal to go on).
pub(crate) fn looks_like_stt_model(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    if id.contains("tts") || id.contains("text-to-speech") {
        return false;
    }
    [
        "whisper",
        "transcribe",
        "voxtral",
        "parakeet",
        "canary",
        "-asr",
        "speech-to-text",
        "-stt",
    ]
    .iter()
    .any(|k| id.contains(k))
}

/// Filter a provider catalogue down to STT-capable models. When the heuristic
/// recognizes nothing (an unknown platform's naming scheme), the full list is
/// returned instead — a long dropdown beats an empty one.
fn filter_stt_models(all: Vec<ModelChoice>) -> Vec<ModelChoice> {
    let filtered: Vec<ModelChoice> = all
        .iter()
        .filter(|c| looks_like_stt_model(&c.id))
        .cloned()
        .collect();
    if filtered.is_empty() {
        all
    } else {
        filtered
    }
}

/// Fetch the transcription models a host exposes: `GET {base_url}/models`
/// (the OpenAI-compatible shape every `/audio/transcriptions` host also
/// speaks), filtered to STT-looking ids. Used by the Settings dropdown's live
/// fallback and the daily prefetch sweep.
pub async fn list_stt_models(base_url: &str, api_key: &str) -> anyhow::Result<Vec<ModelChoice>> {
    // Provider "openai" routes to the shared OpenAI-compat lister with our
    // explicit base_url, which is exactly the request shape we need.
    let all = crate::providers::list_available_models("openai", Some(base_url), api_key).await?;
    Ok(filter_stt_models(all))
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

    #[test]
    fn transcript_parses_and_trims() {
        assert_eq!(
            extract_transcript(r#"{"text":" hello world \n"}"#).as_deref(),
            Some("hello world")
        );
        // verbose_json-style extras around `text` don't break extraction
        assert_eq!(
            extract_transcript(r#"{"task":"transcribe","text":"hi","duration":1.2}"#).as_deref(),
            Some("hi")
        );
        assert_eq!(extract_transcript("not json"), None);
        assert_eq!(extract_transcript(r#"{"no_text":true}"#), None);
    }

    #[test]
    fn deepgram_transcript_parses_from_the_results_tree() {
        let body = r#"{"metadata":{"request_id":"x"},"results":{"channels":[
            {"alternatives":[{"transcript":" hello, deepgram ","confidence":0.9},
                             {"transcript":"wrong one"}]}
        ]}}"#;
        assert_eq!(
            extract_deepgram_transcript(body).as_deref(),
            Some("hello, deepgram")
        );
        assert_eq!(extract_deepgram_transcript("not json"), None);
        assert_eq!(extract_deepgram_transcript(r#"{"results":{}}"#), None);
    }

    #[test]
    fn silence_artifacts_are_dropped() {
        for s in [
            "Thank you.",
            "thank you",
            "  Thank  you!!  ",
            "THANK YOU SO MUCH",
            "Thanks for watching!",
            "you",
            "You.",
            "Bye.",
            "[Music]",
            "(upbeat music)",
            "[BLANK_AUDIO]",
            "...",
            ".",
            "   ",
            "Subtitles by the Amara.org community",
        ] {
            assert!(is_silence_artifact(s), "should be dropped: {s:?}");
        }
    }

    #[test]
    fn real_speech_survives_the_artifact_filter() {
        // The filter matches whole transcripts only: a real sentence that
        // contains an artifact phrase, or is merely short, must get through.
        for s in [
            "Thank you for adding that to my calendar",
            "thanks, now send it to Maria",
            "What's on my schedule today?",
            "turn on the lights",
            "yes",
            "no",
            "stop",
            "[Music] turn on the lights",
            "Can you thank her for me?",
        ] {
            assert!(!is_silence_artifact(s), "should survive: {s:?}");
        }
    }

    #[test]
    fn artifact_check_handles_degenerate_delimiters() {
        // A lone "*" opens and closes on the same byte; without the length
        // guard the inner slice inverts and panics. It still ends up dropped —
        // as punctuation-only, via the normalizer rather than the tag rule.
        assert!(is_silence_artifact("*"));
        assert!(is_silence_artifact("["));
        assert!(is_silence_artifact("[]"));
        assert!(is_silence_artifact("*silence*"));
        // Real speech wrapped in stray delimiters is still speech — the tag
        // rule matches on the described event, not on the wrapper.
        assert!(!is_silence_artifact("*turn on the lights*"));
        assert!(!is_silence_artifact("(remind me to call the bank)"));
    }

    #[test]
    fn normalize_artifact_collapses_case_and_punctuation() {
        assert_eq!(normalize_artifact("  Thank, YOU!! "), "thank you");
        assert_eq!(normalize_artifact("..."), "");
        assert_eq!(normalize_artifact("Amara.org"), "amara org");
    }

    #[test]
    fn media_recorder_mime_with_codecs_is_valid() {
        // The exact strings browsers put on MediaRecorder blobs must pass the
        // validity gate, or the part would silently lose its content type.
        for m in ["audio/webm;codecs=opus", "audio/webm", "audio/mp4"] {
            assert!(m.parse::<mime_guess::mime::Mime>().is_ok(), "{m}");
        }
    }

    #[test]
    fn stt_filter_keeps_transcription_models_and_drops_tts() {
        // A realistic Groq catalogue slice: chat models, TTS, and whisper.
        let all = vec![
            choice("llama-3.3-70b-versatile"),
            choice("whisper-large-v3-turbo"),
            choice("distil-whisper-large-v3-en"),
            choice("playai-tts"),
            choice("gpt-4o-mini-transcribe"),
        ];
        let got = filter_stt_models(all);
        let ids: Vec<&str> = got.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "whisper-large-v3-turbo",
                "distil-whisper-large-v3-en",
                "gpt-4o-mini-transcribe"
            ]
        );
    }

    #[test]
    fn stt_filter_falls_back_to_full_list_when_nothing_matches() {
        // An unknown platform whose naming the heuristic doesn't recognize:
        // return everything rather than an empty dropdown.
        let all = vec![choice("acme-audio-1"), choice("acme-audio-2")];
        assert_eq!(filter_stt_models(all).len(), 2);
    }
}
