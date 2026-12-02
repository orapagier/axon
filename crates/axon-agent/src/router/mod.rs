pub mod model_router;
pub mod service_map;
pub mod tool_router;
pub use model_router::{
    call_llm, call_llm_with_options, drain_alerts, format_alerts, get_status, has_available_role,
    has_stt_pool, health_check, pool_model_by_name, reset_model, speak_with_router,
    transcribe_with_router, update_models, CallLlmOptions, RouterAlert, RouterState, SharedRouter,
    TtsRoute, STT_ROLE, TTS_ROLE,
};
pub(crate) use model_router::{stt_config_for, tts_config_for};
pub use tool_router::ToolRouter;
