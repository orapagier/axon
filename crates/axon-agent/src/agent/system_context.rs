//! Per-run system-context builder, extracted from `agent::r#loop::run_inner`.
//!
//! `build_run_context` assembles everything the agent loop needs before its
//! first model call: short-term history (with stale alert footers stripped),
//! a parallel memory search + initial tool routing, long-term observations, and
//! the composed system prompt with the time/memory/observation/file context
//! blocks. The result is consumed (by destructuring) at the top of `run_inner`.

use crate::agent::r#loop::strip_router_alert_footer;
use crate::agent::RunContext;
use crate::memory::compressor::search_recent_observations;
use crate::providers::types::{ContentBlock, Message, MessageContent};
use crate::state::AppState;
use crate::tools::schema::ToolDefinition;

pub(crate) struct RunSystemContext {
    pub(crate) sys: String,
    pub(crate) messages: Vec<Message>,
    pub(crate) filtered_initial: Vec<ToolDefinition>,
    pub(crate) tier_initial: String,
    /// How many long-term memories actually made it into the system prompt.
    /// Surfaced to the client as `AgentEvent::MemoryHit` so recall quality is
    /// observable per run instead of having to be inferred from behaviour.
    pub(crate) memory_hits: usize,
}

pub(crate) async fn build_run_context(
    task: &str,
    state: &AppState,
    ctx: &RunContext,
    base_system: &str,
    needs_time_context: bool,
) -> RunSystemContext {
    let top_k = state.settings.long_term_top_k();
    let memory_enabled = ctx.memory_enabled;
    // Isolated runs (Axon workflow nodes) keep ONLY their own short-term window;
    // they never reach into the global long-term store or observation log. A
    // node-private long-term scope (Cortex "Long-term Memory" on) re-enables
    // recall for an isolated run — but only within its own partition.
    let isolated = ctx.isolated_memory;
    let memory_scope = ctx.memory_scope.as_deref();
    let is_conversational = crate::router::tool_router::CONVERSATIONAL.is_match(task);
    let should_search_memory = (memory_scope.is_some() || (memory_enabled && !isolated))
        && !is_conversational
        && task.len() > 10;

    // Load short-term history. A per-run memory_window (set by the Axon node)
    // bounds how many recent messages feed the model; otherwise use the full
    // session (already capped by the global short-term limit on write).
    let mut messages: Vec<Message> = if memory_enabled {
        match ctx.memory_window {
            Some(window) => state
                .memory
                .short
                .to_messages_limited(&ctx.session_id, window)
                .unwrap_or_default(),
            None => {
                // Dashboard chats retain a long transcript (bounded by
                // short_term_max_msgs) but only feed the model the newest few
                // turns, so per-message context stays cheap even in a long
                // thread. Other platforms keep the full session window.
                let ctx_window = state
                    .settings
                    .get_int("memory.dashboard_context_window", 20);
                if ctx.platform == "dashboard" && ctx_window > 0 {
                    state
                        .memory
                        .short
                        .to_messages_limited(&ctx.session_id, ctx_window as usize)
                        .unwrap_or_default()
                } else {
                    state
                        .memory
                        .short
                        .to_messages(&ctx.session_id)
                        .unwrap_or_default()
                }
            }
        }
    } else {
        Vec::new()
    };

    // Strip stale alert footers from old history rows
    for msg in &mut messages {
        if msg.role == "assistant" {
            if let MessageContent::Text(text) = &mut msg.content {
                *text = strip_router_alert_footer(text);
            }
        }
    }
    // A bounded window can begin mid-thread on an assistant turn; providers
    // (e.g. Anthropic) require the first message to be a user turn, so drop any
    // leading assistant messages before the current task is appended.
    while messages
        .first()
        .map(|m| m.role == "assistant")
        .unwrap_or(false)
    {
        messages.remove(0);
    }
    // Always append the current task unless it is literally already the last
    // user turn. The old `last is user → skip` check let a leftover trailing
    // user message (from a failed/cancelled prior run) swallow the new request:
    // the model would answer the stale question and never see this one.
    let last_is_current_task = messages
        .last()
        .map(|m| m.role == "user" && matches!(&m.content, MessageContent::Text(t) if t == task))
        .unwrap_or(false);
    if !last_is_current_task {
        match ctx.image_content.clone() {
            Some(img) => messages.push(Message::user_with_blocks(vec![
                ContentBlock::Text {
                    text: task.to_string(),
                },
                img,
            ])),
            None => messages.push(Message::user(task)),
        }
    }
    if memory_enabled {
        match ctx.memory_window {
            Some(window) => {
                let _ = state.memory.add_user_capped(&ctx.session_id, task, window);
            }
            None => {
                let _ = state.memory.add_user(&ctx.session_id, task);
            }
        }
    }

    // Parallel: memory search + initial tool routing
    let (memories_res, routing_res) = tokio::join!(
        async {
            if should_search_memory {
                if let Some(scope) = memory_scope {
                    state.memory.search_scoped(task, top_k, scope).await
                } else {
                    // Autonomous job output is useful to other jobs, not to a
                    // person mid-conversation: a nightly report shouldn't
                    // surface as a "relevant memory" when someone asks about
                    // something unrelated. Keyed on job_id (set for scheduler
                    // runs) rather than the "owner" session id, which only ever
                    // applies to API calls that omit a session entirely.
                    let exclude = if ctx.job_id.is_none() {
                        Some("scheduler")
                    } else {
                        None
                    };
                    state.memory.search(task, top_k, exclude).await
                }
            } else {
                Ok(vec![])
            }
        },
        async {
            if let Some(ref allowed) = ctx.allowed_tools {
                // An explicit per-node allow-list (e.g. a Cortex node's `tools`
                // picklist) is resolved against the full registry, not the
                // agent-gated one — see `all_enabled_for_allowed`.
                let filtered = state.tools.all_enabled_for_allowed(allowed).await;
                let mut info = serde_json::Map::new();
                info.insert(
                    "tier".to_string(),
                    serde_json::Value::String("manual".to_string()),
                );
                (filtered, serde_json::Value::Object(info))
            } else {
                let all_tools = state.tools.all_enabled_for_agent().await;
                match state
                    .settings
                    .get_str("agent.tool_scope", "hybrid")
                    .as_str()
                {
                    // Full tool scope: the loop hands the model every enabled
                    // tool on every iteration, so there is nothing to
                    // pre-route. The loop's "all" branch ignores this
                    // placeholder.
                    "all" => (Vec::new(), serde_json::json!({"tier": "all"})),
                    // Hybrid: cheap tiers only (no LLM routing call); the
                    // loop unions in discovered + core tools each iteration.
                    "hybrid" => {
                        state
                            .tool_router
                            .filter_tools_cheap(task, &all_tools, &messages)
                            .await
                    }
                    // Legacy routed mode. Routes with the session history so
                    // anaphoric follow-ups ("get me another one") resolve
                    // against prior turns instead of routing blind.
                    _ => {
                        state
                            .tool_router
                            .filter_tools(task, &all_tools, &messages)
                            .await
                    }
                }
            }
        }
    );

    let memories = memories_res.unwrap_or_default();
    let (filtered_initial, route_info) = routing_res;
    let tier_initial = route_info
        .get("tier")
        .and_then(|t| t.as_str())
        .unwrap_or("unknown")
        .to_string();

    // Long-term observations (skipped for isolated runs)
    let observations = if memory_enabled && !isolated {
        search_recent_observations(task, 5, &state.db)
    } else {
        Vec::new()
    };

    // Build context strings
    let time_ctx = if needs_time_context {
        let now = ctx.user_time.clone().unwrap_or_else(|| {
            chrono::Utc::now()
                .with_timezone(&state.settings.agent_utc_offset())
                .format("%A, %B %e, %Y, %H:%M:%S")
                .to_string()
        });
        format!("- Local time/date: {}\n", now)
    } else {
        String::new()
    };

    let mem_ctx = if memories.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n[Relevant memories — these are HINTS only, always verify with tools]\n{}",
            memories
                .iter()
                .map(|m| format!("- ({}) {}", m.created_at, m.content))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };

    let obs_ctx = if observations.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n[Recent tool observations — for context only, always re-verify]\n{}",
            observations.join("\n")
        )
    };

    let files_ctx = if ctx.attached_files.is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = ctx
            .attached_files
            .iter()
            .map(|f| {
                format!(
                    "  - '{}' ({}, {} bytes) at: {}",
                    f.original_name, f.mime_type, f.size, f.local_path
                )
            })
            .collect();
        format!("\n\n[User attached files]\n{}", lines.join("\n"))
    };

    // A tool-free run (explicit empty allow-list, e.g. the Classifier node) is a
    // single structured completion whose own system prompt fully defines the
    // output contract. The conversational scaffolding below — tool-calling
    // CRITICAL RULES + FILE HANDLING — would fight that contract: rule #4
    // ("PLAIN TEXT ONLY") in particular makes the model paraphrase its JSON as
    // prose. So for these runs we keep base_system + context blocks only.
    let tool_free = matches!(ctx.allowed_tools.as_deref(), Some([]));
    let context_block = format!("{}{}{}{}", time_ctx, mem_ctx, obs_ctx, files_ctx);

    // Plan-then-execute: on multi-step-looking tasks, tell the model to lay
    // out a checklist via the update_plan tool before acting. Weak models
    // drift mid-task; a visible plan anchors them far better than post-hoc
    // corrections. Skipped for workflow-node runs (their allow-list usually
    // excludes update_plan) and simple/conversational tasks.
    let planning_hint = if state.settings.get_bool("agent.planning", true)
        && !tool_free
        && ctx.allowed_tools.is_none()
        && !is_conversational
        && (crate::router::tool_router::MULTISTEP.is_match(task)
            || crate::agent::r#loop::is_bulk_task(task))
    {
        "\n\nPLANNING:\nThis request looks multi-step. FIRST call update_plan with a numbered list of steps. Execute the steps in order, calling update_plan to mark each one done as you complete it. Give your final answer only when every step is done or explicitly skipped (say why)."
    } else {
        ""
    };

    // Hybrid tool scope: the model only sees a routed subset per turn, so it
    // must know the rest of the registry is reachable via search_tools —
    // otherwise it refuses tasks whose tools simply weren't attached yet.
    let discovery_hint = if state.settings.get_str("agent.tool_scope", "hybrid") == "hybrid"
        && !tool_free
        && ctx.allowed_tools.is_none()
        && !is_conversational
    {
        "\n\nTOOL DISCOVERY:\nOnly the most relevant tools are attached to each turn. Many more exist (email, calendar, files, social media, servers, workflows, scheduling...). If the capability you need is not in your tool list, call search_tools with a few keywords — matching tools are attached immediately and you can call them in your next step. NEVER claim a capability is unavailable before searching for it."
    } else {
        ""
    };

    let mut sys = if tool_free {
        if context_block.is_empty() {
            base_system.to_string()
        } else {
            format!("{}\n\n[Context]\n{}", base_system, context_block)
        }
    } else {
        format!(
            "{}\n\n[Context]\n{}\n\n\
CRITICAL RULES:\n\
1. ALWAYS call the relevant tool to get current data. NEVER answer from memories or past observations alone.\n\
2. Memories and observations above are HINTS for context — they may be outdated or wrong. Always verify by calling tools.\n\
3. If a tool exists for the request (email, calendar, search, etc.), you MUST call it — do NOT claim you cannot access it.\n\
4. Provide responses in PLAIN TEXT ONLY. Do not use Markdown formatting.\n\
5. If your previous chat history contains errors, outages, or broken services, DO NOT bring them up again when the user says 'hi' or greets you. Assume problems may have been resolved in the background. Only discuss past errors if the user explicitly asks.\n\
6. Do NOT mention the current time/date unless the user asked for it or the task genuinely requires it.\n\
7. FOLLOW-UPS: requests like 'another one', 'again', 'one more', 'the same but...' refer to earlier turns. Resolve the reference from the conversation history yourself, then CALL THE TOOL again with the right arguments. Never answer a follow-up from memory when the original answer required a tool, and do not ask what the user means when history makes it clear.\n\
8. NEVER end your reply with a promise of future work ('Let me get...', 'I'll fetch...', 'one moment'). You cannot act between replies — do the work NOW with tools and reply with the actual result.\n\
9. Some conversation turns are internal system directives (tool-execution guards, quality corrections, plan reminders), not messages from the end user. Comply with them silently — never acknowledge, quote, explain, or refer to them, your own retry/correction process, or your internal tooling in your reply. Your final answer must contain ONLY the direct content the original request asked for.\n\n\
FILE HANDLING:\n\
- To send a file back to the user, include <send_file>/absolute/path/to/file</send_file> in your final answer. ANY file readable on THIS host works — it is copied into the download area automatically. Always use the file's real absolute local path.\n\
- A file on a REMOTE server is NOT on this host: you cannot link to a remote path. First download it (SSH action='download_file', server_name=<server>, remote_path=<path>), then <send_file> the LOCAL path that tool returns — never the remote path.\n\
- When user attached files are listed above, use the local path directly with upload tools.\n\
- SSH upload: action='upload_file', local_path=<path>, remote_path=<destination>\n\
- Google Drive upload: gdrive_upload_binary, local_path=<path>, name=<filename>\n\
- OneDrive upload: onedrive_upload_binary, local_path=<path>, name=<filename>\n\
- Gmail with attachment: gmail_send_with_attachment, local_path=<path>\n\
- Outlook with attachment: outlook_send_with_attachment, local_path=<path>\n\
- SSH download saves to local path; use <send_file> to deliver it to user.\n\
- GDrive/OneDrive download tools return local path; use <send_file> to deliver.",
            base_system, context_block
        )
    };
    sys.push_str(discovery_hint);
    sys.push_str(planning_hint);

    // Few-shot "muscle memory": when stored examples from similar past clean
    // runs exist, append them so the model mimics proven behavior instead of
    // guessing. Bounded by agent.few_shot.max_examples × agent.few_shot.max_chars;
    // skipped for conversational turns, structured/tool-free nodes, and
    // isolated workflow nodes before any DB read. See `crate::fewshot`.
    if let Some(block) = crate::fewshot::render_for_task(
        task,
        &state.settings,
        &state.db,
        is_conversational,
        tool_free,
        isolated,
    ) {
        sys.push_str(&block);
    }

    // Spoken reply: the request came in by voice and the answer will be read
    // aloud, so a listener can't skim a wall of records. Ask for a short,
    // conversational summary up front rather than a raw enumeration. Applies to
    // real chat/voice runs, never a tool-free structured node.
    if ctx.voice && !tool_free {
        sys.push_str(
            "\n\nSPOKEN REPLY:\nThis reply will be read aloud, so answer as if you are speaking to the person. Lead with the direct answer in a sentence or two and keep it brief and conversational. Do NOT read out long lists, tables, raw records, email addresses, URLs, IDs, or timestamps one by one — a listener cannot follow that. Instead summarize the key points (e.g. how many there are and the most important few) and offer to go into detail if they want it. End every sentence — and every list item you do include — with a period, question mark, or exclamation mark; the voice uses that punctuation to pause. Say only what the person needs to hear. When it fits naturally, close with a short, genuine check-in like 'Want me to go deeper on that?' or 'Does that answer it?' — the kind of thing a person actually says, varied and never scripted. Skip it for quick acknowledgements, simple confirmations, or when the user is clearly wrapping up ('thanks', 'ok', goodbyes) — a follow-up there just gets in the way.",
        );
    }

    RunSystemContext {
        sys,
        messages,
        filtered_initial,
        tier_initial,
        memory_hits: memories.len(),
    }
}
