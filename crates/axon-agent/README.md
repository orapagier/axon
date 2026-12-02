# Axon 🧠

Axon is a highly autonomous, multi-platform AI agent ecosystem written entirely in strict **Rust** utilizing `tokio` for massive asynchronous I/O concurrency.

Designed to act as a self-correcting digital assistant (or highly customized persona), Axon seamlessly handles webhooks across multiple platforms, securely operates terminal shells, routes LLM requests efficiently across global providers, and maintains deep semantic context via isolated memory pipelines.

## 🌟 Core Features

### 🔌 Multi-Channel Webhooks & Messaging
Axon bridges the gap between raw LLM intelligence and real-world communication avenues natively:
- **Facebook / Meta**: Automatically reads and intelligently replies to Page Comments and Messenger Chats with engineered human-like delays and context-awareness.
- **Telegram & Discord**: Directly interfaces with chat bots to notify owners, summarize events, or actively converse.
- **Slack**: Enterprise webhook integrations for operations tracking.

### 🧠 Unified AI Memory Architecture
Context tracking is physically split into highly specific vectors to prevent context pollution:
- **Short-Term Memory (SQLite)**: Tracks fast, persistent conversation threads mapped per unique `chat_id` or `user_id`.
- **Long-Term Memory (Qdrant)**: Embeds conversational milestones, facts, and documents into a Vector Database for fast semantic retrieval during future conversations.

### ⚖️ Priority-Aware Load Balancing
Axon does not rely on a single LLM API. The embedded **Model Router** securely stores dozens of API keys across diverse providers *(Google Gemini, Anthropic, Groq, NVIDIA, Cerebras, OpenRouter, Ollama)*.
- **Stateful Priority Scaling**: Assign Priority Tiers (`1`, `2`, `3`) to specific models. Axon enforces mathematically perfect sequential load distribution purely across the highest available tier to evenly spread API usage.
- **Rate-Limit Protections**: If a provider triggers a `429 Too Many Requests`, Axon dynamically quarantines that model, seamlessly falls back to the next available tier without dropping the user's request, and automatically resurrects the locked model exactly when its cooldown logically expires.

### 🛠️ Native System Tools & MCP
Axon acts as the operating intelligence for your local and remote infrastructure:
- **Native Shell Tooling**: Secure, asynchronous `bash`/`powershell` execution explicitly piped through `tokio::process`. Processes are stream-harvested and feature dynamic `tokio::select!` timeout constraints to prevent infinite loops (like `top`) from destroying the agent reasoning loops.
- **Remote SSH Administration**: Securely manage external servers. Credentials (Passwords/Keys) are fully encrypted into SQLite. Axon securely opens tunnels, pushes execution commands, and manages files contextually natively.
- **Model Context Protocol (MCP)**: Native integration for arbitrarily expanding the agent's capabilities via standardized external tool APIs.
- **Quality Assurance Checking**: Employs a secondary fast-LLM pipeline strictly to audit the primary Agent's outputs, correcting hallucinations or tool misuse before sending messages publicly.

### 🖥️ Real-time Web Dashboard
A beautiful, mobile-friendly **Axum HTTP Web Dashboard** that grants total oversight over the agent:
- **Model Key Management**: Dynamically add models, rotate encrypted API keys, or shift Priority logic without restarting the binary.
- **SSH Credentials Management**: Securely add bare-metal servers, bind authentication strategies, and expose them as endpoints to the Agent's SSH array.
- **Memory & Log Viewer**: Live WebSocket connection broadcasting reasoning queues and tool evaluations seamlessly. Directly interact with Axon via the Dashboard Sandbox UI.
- **Agent Prompts**: Dynamically swap out the deep underlying System Prompts overriding Axon's behavior in real-time.

### 🔊 Spoken Replies
The Chat page reads answers aloud sentence by sentence through a fallback ladder: an optional **on-device engine** on the browsing machine (`tools/local-tts`, Piper/Kokoro via sherpa-onnx) → **server Piper** (`tts.piper.enabled`) → a sticky cloud **`role = "tts"`** pool → legacy `tts.*` settings → the browser's built-in voice. Each rung can be switched off; a missing or failing rung falls through without blocking the reply. See the main [README spoken-replies section](../../README.md#spoken-replies--the-speech-ladder).

---

## 🚀 Getting Started

### Prerequisites
- **Rust Toolchain**: 1.88+
- **SQLite**: bundled through the Rust crate — no separate install needed.
- **Qdrant**: a running instance (local or cloud) for long-term memory; optional for a first run.

### Environment & Configuration
Axon's dashboard manages all internal logic natively, but you can bootstrap your environment variables via a standard `.env` configuration mapping your foundational variables (like `AXON_PORT`, `AXON_MASTER_KEY`, and `QDRANT_URL`).

### Build & Run
```bash
cargo build --release
cargo run --release
```
_The dashboard and API bind `0.0.0.0:${AXON_PORT}` (default `3000`) so they are reachable from other devices. Set `AXON_MASTER_KEY` before the first boot; put the agent behind TLS (or a firewall/VPN) if it is exposed beyond localhost. See the main [README security section](../../README.md#-security)._

---

## 🔒 Security

- **Auth:** every `/api/*` route and `/ws` requires `AXON_MASTER_KEY`; boot refuses to start without it unless `AXON_DEV=1`. REST clients send `Authorization: Bearer …`; the browser WebSocket offers the key as the `axon-ws.<key>` subprotocol.
- **Encryption:** API keys, SSH credentials, and MCP keys are encrypted with AES-256-GCM before they reach SQLite. Current `v4` values use one scrypt-derived KEK per process (fixed app salt) plus a fresh nonce per value; older `v3`/`v2` values are read and migrated to `v4` on boot or key rotation.
- **Command guard, not a sandbox:** `shell_tool` refuses catastrophic commands (recursive deletes of `/` or `$HOME`, `mkfs`, raw `dd`, recursive `chmod`/`chown`, account/firewall changes) but ordinary commands run as the Axon process user. **Run Axon unprivileged.**
- **Webhooks:** provider webhooks are signature/verification checked where the provider supports it (Facebook HMAC, Telegram secret token); OAuth callbacks and media routes are public by design.
