<script setup>
import { ref, computed, onMounted, onUnmounted, nextTick, watch } from 'vue'
import { subscribe, wsSend, wsStatus } from '../lib/ws.js'
import { get, put, del, postForm, postRaw } from '../lib/api.js'
import { toast, notifyBell, toastsSuppressed } from '../lib/toast.js'
import { addNotification } from '../lib/notifications.js'
import { confirmDialog } from '../lib/confirm.js'
import { renderMarkdown } from '../lib/markdown.js'
import { hydrateSecureImages, onSecureLinkClick } from '../lib/secureFile.js'
import { createWakeWord, wakeWordSupported, WakeEnrollmentRequired, FOLLOWUP_CAPTURE } from '../lib/wakeword.js'
import { openMicrophone } from '../lib/microphone.js'
import { playWakeAck, prefetchWakeAck, stopPrompt, withoutWakeAck } from '../lib/voiceprompts.js'
import { watchSpeech } from '../lib/speechCapture.js'
import { buildTtsEnvelope, readLevel } from '../lib/audioLevel.js'
import { loadVoiceTuning, saveVoiceTuning, VOICE_TUNING_RANGES, VOICE_TUNING_DEFAULTS } from '../lib/voiceTuning.js'
import { probeLocal, synthLocal } from '../lib/ttsLocal.js'
import { plainTextForSpeech } from '../lib/speechText.js'
import SearchInput from '../components/SearchInput.vue'
import VoiceOrb from '../components/VoiceOrb.vue'
import EnrollWakeWord from '../components/EnrollWakeWord.vue'

// Each message: { role:'user'|'agent'|'trace', text, meta?, trace:[], thinking?:boolean }
const messages = ref([])
const input = ref('')
const disabled = ref(false)
const emit = defineEmits(['open-chat'])
const voiceModeActive = ref(false)
const messagesEl = ref(null)
const inputEl = ref(null)
// <img> tags for /api images render as data-axon-src (see markdown.js);
// hydrate them with authenticated blob URLs after each DOM update.
watch(messages, () => hydrateSecureImages(messagesEl.value), { flush: 'post', deep: true })
const starterPrompts = [
  { title: 'Check my connections', topic: 'Services', text: 'Summarize my connected services and tell me what is missing.' },
  { title: 'Design a lead workflow', topic: 'Workflows', text: 'Help me design a workflow for inbound lead qualification.' },
  { title: 'Review model routing', topic: 'Models', text: 'Review my model setup and suggest a cleaner routing strategy.' },
]

// Current in-flight agent response
let currentRunId = null
// run_ids abandoned by a barge-in: a barge sends a NEW task on the same session
// (which the server auto-supersedes the old run for), but the old run's in-flight
// tokens and its superseded terminal event keep arriving — dropping them by
// run_id stops the interrupted reply from polluting or ending the one that
// replaced it. Same approach as the Android client. Cleared per conversation.
const abandonedRuns = new Set()
let agentIdx = -1 // index in messages[] of the in-progress agent msg
let traceIdx = -1 // index of the trace block preceding it
let runWatchdog = null // unsticks a run whose terminal 'done'/'error' never arrives

// A run locks the UI until its 'done'/'error' arrives, but the server binds a
// run to the socket it started on: if that socket drops (a mobile network blip,
// a half-open connection that never fires onclose), reconnecting yields a fresh
// socket that the old run is not attached to, so its terminal event is never
// redelivered — the UI would spin on "Thinking…" forever. This inactivity
// watchdog is the backstop: every run event refreshes it (see handleWsEvent),
// so it only fires when the stream has gone genuinely silent, well past any
// normal gap between events but far short of forever. Server run cap is 300s;
// a live run streams status/tool/token events throughout, so 90s of total
// silence means the stream is dead, not slow.
const RUN_INACTIVITY_MS = 90000
function armRunWatchdog() {
  clearTimeout(runWatchdog)
  runWatchdog = setTimeout(onRunStalled, RUN_INACTIVITY_MS)
}
function clearRunWatchdog() {
  clearTimeout(runWatchdog)
  runWatchdog = null
}
function onRunStalled() {
  if (!disabled.value) return
  abandonRun('No response — the connection may have dropped. Please try again.', 'interrupted — timed out')
}

// Conversation threads (ChatGPT-style). Each thread has its own session_id, so
// the agent only sees that thread's history; long-term memory stays shared.
const conversations = ref([])
const currentSessionId = ref(null)
// The conversation list becomes a drawer below the wide desktop layout.
const historyOpen = ref(false)

// Chat-history search (over message content, not just titles). Debounced
// against the /conversations/search endpoint; an empty query restores the
// normal newest-first sidebar list.
const historySearch = ref('')
const historyResults = ref(null) // null = not searching; [] = searching, no matches
let historySearchTimer = null

const sidebarConversations = computed(() => (historyResults.value !== null ? historyResults.value : conversations.value))

watch(historySearch, (q) => {
  clearTimeout(historySearchTimer)
  const trimmed = q.trim()
  if (!trimmed) {
    historyResults.value = null
    return
  }
  historySearchTimer = setTimeout(async () => {
    try {
      const res = await get(`/conversations/search?q=${encodeURIComponent(trimmed)}`)
      historyResults.value = res.conversations || []
    } catch {
      historyResults.value = []
    }
  }, 300)
})

// Splits a snippet like "…before <mark>match</mark> after…" into plain-text
// and highlighted segments so it can be rendered without v-html (message
// content is user-typed and must stay escaped even inside a highlight).
function highlightSegments(snippet) {
  if (!snippet) return []
  return snippet
    .split(/(<mark>.*?<\/mark>)/g)
    .filter(Boolean)
    .map((part) => {
      const m = part.match(/^<mark>([\s\S]*)<\/mark>$/)
      return m ? { text: m[1], mark: true } : { text: part, mark: false }
    })
}

// Inline rename state: the conversation id currently being edited + its draft.
const renamingId = ref(null)
const renameText = ref('')
const renameEl = ref(null)

// crypto.randomUUID needs a secure context (https/localhost); fall back to a
// v4 generator so plain-http dashboards still get unique ids.
function uuid() {
  if (typeof crypto !== 'undefined' && crypto.randomUUID) return crypto.randomUUID()
  return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (c) => {
    const r = (Math.random() * 16) | 0
    const v = c === 'x' ? r : (r & 0x3) | 0x8
    return v.toString(16)
  })
}

// Stored traces carry the server palette from when the run was recorded.
const savedTraceColors = {
  '#98a6a1': 'var(--muted)',
  '#d7e7bc': 'var(--green)',
  '#b5cbc6': 'var(--muted)',
  '#d9c187': 'var(--yellow)',
  '#b7d79a': 'var(--green)',
  '#e4a1a1': 'var(--red)',
}

function rowToMessage(m) {
  if (m.role === 'trace') {
    // Persisted reasoning trace — rehydrated collapsed to save space.
    const trace = (Array.isArray(m.items) ? m.items : []).map(item => ({
      ...item,
      color: savedTraceColors[item.color] || 'var(--muted)',
    }))
    return { role: 'trace', trace, collapsed: true }
  }
  // noAnim: rehydrated history must not replay the fade-in-up entrance —
  // reopening a long thread otherwise animates every bubble at once.
  return m.role === 'assistant'
    ? { role: 'agent', text: m.content, thinking: false, meta: '', status: '', noAnim: true }
    : { role: 'user', text: m.content, noAnim: true }
}

// Collapse the in-flight trace block once its run is over; it stays available
// behind the "Reasoning" toggle instead of taking up transcript space.
function collapseTrace() {
  if (traceIdx >= 0 && messages.value[traceIdx]) {
    messages.value[traceIdx].collapsed = true
  }
}

function resetRunTrackers() {
  currentRunId = null
  agentIdx = -1
  traceIdx = -1
  clearRunWatchdog()
}

// Resolve a run that ended without a clean 'done' (socket dropped mid-run, the
// watchdog tripped): unlock the composer, mark the bubble, retire any read-
// aloud, and — crucially — recover hands-free, which the older wsStatus watcher
// left stuck on the "Thinking…" orb because handsFreePhase never changed again.
function abandonRun(bubbleText, metaText) {
  if (agentIdx >= 0) {
    const m = messages.value[agentIdx]
    m.thinking = false
    m.status = ''
    if (!m.text) m.text = bubbleText
    else m.meta = metaText
  }
  speakReplyOnDone = false
  abortStreamingSpeech()
  collapseTrace()
  resetRunTrackers()
  disabled.value = false
  voiceModeActive.value = false
  if (handsFreeActive.value) endHandsFree()
}

async function loadConversations() {
  try {
    const res = await get('/conversations')
    conversations.value = res.conversations || []
  } catch {
    /* sidebar is best-effort; leave the list as-is on failure */
  }
}

// Convenience autofocus (on mount, new chat, run finish) is desktop-only:
// on touch devices a programmatic focus pops the on-screen keyboard
// uninvited — native chat apps never open the keyboard on their own.
const AUTOFOCUS_OK = !window.matchMedia('(pointer: coarse)').matches
function focusComposer() {
  if (AUTOFOCUS_OK) inputEl.value?.focus()
}

function newChat() {
  cancelVoiceInput()
  currentSessionId.value = uuid()
  messages.value = []
  abandonedRuns.clear()
  resetRunTrackers()
  stopSpeaking()
  disabled.value = false
  historyOpen.value = false
  voiceModeActive.value = false
  nextTick(() => focusComposer())
}

async function openConversation(id) {
  historyOpen.value = false
  if (id === currentSessionId.value) return
  if (disabled.value) return
  voiceModeActive.value = false
  cancelVoiceInput()
  currentSessionId.value = id
  resetRunTrackers()
  stopSpeaking()
  try {
    const res = await get(`/conversations/${id}/messages`)
    messages.value = (res.messages || []).map(rowToMessage)
  } catch {
    messages.value = []
  }
  scrollBottom(true)
}

async function removeConversation(id) {
  const ok = await confirmDialog('This conversation and its messages will be permanently deleted. This action cannot be undone.', {
    title: 'Delete Conversation',
    confirmText: 'Delete',
  })
  if (!ok) return
  try {
    await del(`/conversations/${id}`)
  } catch {
    toast('Failed to delete conversation', false)
    return
  }
  if (id === currentSessionId.value) newChat()
  loadConversations()
}

function startRename(c) {
  renamingId.value = c.id
  renameText.value = c.title || ''
  nextTick(() => {
    // refs inside v-for collect into an array; fall back to a bare ref.
    const el = Array.isArray(renameEl.value) ? renameEl.value[0] : renameEl.value
    el?.focus()
    el?.select()
  })
}

function cancelRename() {
  renamingId.value = null
  renameText.value = ''
}

async function commitRename(c) {
  if (renamingId.value !== c.id) return // already committed/cancelled
  const title = renameText.value.trim()
  renamingId.value = null
  if (!title || title === c.title) return
  c.title = title // optimistic
  try {
    await put(`/conversations/${c.id}`, { title })
  } catch {
    toast('Failed to rename conversation', false)
    loadConversations()
  }
}

function prettyStatus(text) {
  if (!text) return 'Thinking...'
  if (text.startsWith('Iteration ')) return 'Working on it...'
  return text
}

function handleWsEvent(ev) {
  // A run a barge already walked away from: ignore its tail tokens and its
  // superseded/late "done" so they can't touch the reply that replaced it.
  if (ev.run_id && abandonedRuns.has(ev.run_id)) return
  if (!currentRunId && ev.run_id) currentRunId = ev.run_id
  // Any event for the live run means the stream is alive — push the stall
  // watchdog back out. (Terminal events also refresh here, then clear it via
  // resetRunTrackers in their case below; order is harmless.)
  if (disabled.value && ev.run_id && ev.run_id === currentRunId) armRunWatchdog()

  switch (ev.type) {
    case 'thinking':
      if (ev.run_id !== currentRunId) break
      if (traceIdx >= 0) {
        messages.value[traceIdx].trace.push({ text: `... ${ev.text}`, color: 'var(--muted)' })
      }
      if (agentIdx >= 0 && messages.value[agentIdx].thinking) {
        messages.value[agentIdx].status = prettyStatus(ev.text)
      }
      break

    case 'model': {
      if (ev.run_id !== currentRunId) break
      const dur = ev.duration_ms ? ` (${ev.duration_ms}ms)` : ''
      if (traceIdx >= 0) {
        messages.value[traceIdx].trace.push({
          text: `Model ${ev.model} iter ${ev.iteration}${dur}`,
          color: 'var(--green)',
        })
      }
      if (agentIdx >= 0 && messages.value[agentIdx].thinking) {
        messages.value[agentIdx].status = `Model ${ev.model} responded`
      }
      break
    }

    case 'tools': {
      if (ev.run_id !== currentRunId) break
      const par = ev.parallel ? 'parallel' : 'sequential'
      if (traceIdx >= 0) {
        messages.value[traceIdx].trace.push({
          text: `Tools ${ev.tier} -> [${(ev.tools || []).join(', ')}] ${par}`,
          color: 'var(--muted)',
        })
      }
      if (agentIdx >= 0 && messages.value[agentIdx].thinking && (ev.tools || []).length) {
        messages.value[agentIdx].status = `Planning with ${(ev.tools || []).length} tool${(ev.tools || []).length > 1 ? 's' : ''}...`
      }
      break
    }

    case 'tool_start':
      if (ev.run_id !== currentRunId) break
      if (traceIdx >= 0) {
        messages.value[traceIdx].trace.push({
          id: ev.tool_call_id,
          text: `Start ${ev.tool}...`,
          color: 'var(--yellow)',
        })
      }
      if (agentIdx >= 0 && messages.value[agentIdx].thinking) {
        messages.value[agentIdx].status = `Using ${ev.tool.replaceAll('_', ' ')}...`
      }
      break

    case 'tool_end':
      if (ev.run_id !== currentRunId) break
      if (traceIdx >= 0) {
        const items = messages.value[traceIdx].trace
        const i = items.findIndex((x) => x.id === ev.tool_call_id)
        if (i >= 0) {
          items[i] = {
            ...items[i],
            text: `${ev.ok ? 'OK' : 'ERR'} ${ev.tool} ${ev.duration_ms}ms`,
            color: ev.ok ? 'var(--green)' : 'var(--red)',
          }
        } else {
          items.push({
            text: `${ev.ok ? 'OK' : 'ERR'} ${ev.tool} ${ev.duration_ms}ms`,
            color: ev.ok ? 'var(--green)' : 'var(--red)',
          })
        }
      }
      if (agentIdx >= 0 && messages.value[agentIdx].thinking) {
        messages.value[agentIdx].status = ev.ok ? 'Processing tool results...' : `Recovering from ${ev.tool} error...`
      }
      break

    case 'token':
      if (ev.run_id !== currentRunId) break
      if (agentIdx >= 0) {
        messages.value[agentIdx].thinking = false
        messages.value[agentIdx].status = ''
        messages.value[agentIdx].text += ev.text
        // Voice reply: feed tokens to the streamed read-aloud so speech starts
        // with the first sentence, not after 'done'. Server TTS only (the
        // browser voice can't synthesize incrementally); audioSupported gates it.
        if (speakReplyOnDone && audioSupported) {
          if (!streamingSpeech) streamingSpeech = makeStreamingSpeech(agentIdx)
          streamingSpeech.append(ev.text)
        }
        scrollBottom()
      }
      break

    case 'memory_hit':
      if (ev.run_id !== currentRunId) break
      if (traceIdx >= 0) {
        messages.value[traceIdx].trace.push({ text: `${ev.count} memories retrieved`, color: 'var(--muted)' })
      }
      break

    case 'notification': {
      // Server-wide broadcasts (empty run_id) belong to App.vue's app-wide
      // handler — handling them here too would double them in the bell.
      if (!ev.run_id) break
      if (currentRunId && ev.run_id !== currentRunId) break
      const title = (ev.title || '').trim()
      const message = (ev.message || '').trim()
      const body = title ? `${title}\n${message}` : (message || 'Notification')
      const ok = (ev.level || '').toLowerCase() !== 'error'
      // Backend-pushed notifications (watchers, background jobs) are
      // review-worthy: record in the bell, not just a transient toast.
      notifyBell(body, ok)
      break
    }

    case 'done':
      if (ev.run_id !== currentRunId) break
      if (agentIdx >= 0) {
        messages.value[agentIdx].thinking = false
        messages.value[agentIdx].status = ''
        // Tokens now stream live (raw model text); full_text is the server's
        // post-processed answer (reasoning stripped, markdown cleaned, file
        // links staged) — always authoritative, so replace whatever streamed.
        if (ev.full_text) {
          messages.value[agentIdx].text = ev.full_text
        }
        const dur = ev.total_duration_ms ? ` | ${ev.total_duration_ms}ms` : ''
        messages.value[agentIdx].meta = `${ev.iterations} iter | ${ev.total_tokens} tokens${dur}`
      }
      if (speakReplyOnDone) {
        speakReplyOnDone = false
        if (agentIdx >= 0 && canSpeak) {
          const wantFollowup = handsFreeActive.value && wakeEnabled.value && wake?.running
          if (streamingSpeech && streamingSpeech.hasContent()) {
            // The reply was streamed sentence-by-sentence during generation;
            // just flush the tail and let it play out. followupEligible is set
            // BEFORE finish() because a short reply can drain synchronously and
            // fire the controller's natural-end callback (which reads it) now.
            followupEligible = wantFollowup
            streamingSpeech.finish()
          } else {
            // No streamed audio (server sent full_text only, or no Audio API):
            // speak the whole reply in one shot. Arm follow-up AFTER toggleSpeak,
            // whose synchronous stopSpeaking() prefix would clear the flag.
            abortStreamingSpeech()
            toggleSpeak(agentIdx)
            followupEligible = wantFollowup
          }
        }
      }
      collapseTrace()
      resetRunTrackers()
      disabled.value = false
      // If nothing can be spoken there's no read-aloud to end the exchange;
      // popups can come back right away.
      if (!canSpeak || (!streamingSpeech && speakingIdx.value < 0 && followupTimer === null)) endHandsFree()
      // Reconcile the sidebar: a brand-new thread now has a backend title, and
      // the active thread bubbles to the top by updated_at.
      loadConversations()
      flushPendingVoice()
      break

    case 'error':
      if (ev.run_id !== currentRunId) break
      if (agentIdx >= 0) {
        messages.value[agentIdx].thinking = false
        messages.value[agentIdx].status = ''
      }
      // Run failures (model router exhaustion, agent errors) need review —
      // keep them in the bell as well as flashing a toast.
      notifyBell(ev.message || 'Agent error', false)
      speakReplyOnDone = false
      abortStreamingSpeech()
      collapseTrace()
      resetRunTrackers()
      disabled.value = false
      endHandsFree()
      flushPendingVoice()
      break
  }
}

// instant: jump without the CSS smooth-scroll — opening an old conversation
// must not animate from the top of the whole transcript.
async function scrollBottom(instant = false) {
  await nextTick()
  if (messagesEl.value) {
    if (instant) messagesEl.value.scrollTo({ top: messagesEl.value.scrollHeight, behavior: 'instant' })
    else messagesEl.value.scrollTop = messagesEl.value.scrollHeight
  }
}

function adjustInputHeight() {
  if (!inputEl.value) return
  inputEl.value.style.height = 'auto'
  inputEl.value.style.height = `${Math.min(inputEl.value.scrollHeight, 160)}px`
}

function useStarterPrompt(prompt) {
  input.value = prompt
  nextTick(() => {
    adjustInputHeight()
    inputEl.value?.focus()
  })
}

async function send() {
  const msg = input.value.trim()
  if (!msg || disabled.value) return
  input.value = ''
  adjustInputHeight()
  await sendMessage(msg, false)
}

// The one path into a run: push the user bubble, open the trace + agent
// placeholders, and ship the task. Voice sends (push-to-talk and the wake
// word) call this directly with voice=true — spoken text never routes through
// the composer, and the reply is read aloud when the run completes.
async function sendMessage(msg, voice) {
  if (!msg || disabled.value) return
  stopSpeaking()
  if (!voice) endHandsFree()
  speakReplyOnDone = voice
  if (!currentSessionId.value) newChat()

  voiceModeActive.value = voice
  if (voice && !handsFreeActive.value) {
    historyOpen.value = false
    emit('open-chat')
  }

  messages.value.push({ role: 'user', text: msg })
  disabled.value = true
  armRunWatchdog()

  // Add trace block (expanded while the run streams) then agent bubble
  messages.value.push({ role: 'trace', trace: [], collapsed: false })
  messages.value.push({ role: 'agent', text: '', thinking: true, meta: '', status: 'Thinking...' })

  traceIdx = messages.value.length - 2
  agentIdx = messages.value.length - 1

  // Optimistically surface a brand-new thread in the sidebar right away; the
  // 'done' handler reconciles it with the server's title/order.
  if (!conversations.value.some((c) => c.id === currentSessionId.value)) {
    conversations.value.unshift({
      id: currentSessionId.value,
      title: msg.slice(0, 60) || 'New chat',
      updated_at: '',
    })
  }

  await scrollBottom()
  // `voice` tells the agent the reply will be read aloud, so it answers with a
  // short spoken summary instead of a raw dump (see the server SPOKEN REPLY hint).
  const sent = wsSend({ task: msg, session_id: currentSessionId.value, voice })
  if (!sent) {
    // Socket is down — undo the placeholders and give the message back
    // instead of dropping it silently and locking the input forever. A spoken
    // message has no composer to return to, so it's kept in the bell instead.
    messages.value.splice(voice ? traceIdx - 1 : traceIdx, voice ? 3 : 2)
    traceIdx = -1
    agentIdx = -1
    disabled.value = false
    endHandsFree()
    if (voice) notifyBell(`Voice message not sent — not connected: "${msg}"`, false)
    else input.value = msg
    toast('Not connected to the agent yet — retry once the status shows Connected.', false)
  }
}

// A transcript that landed while a run was streaming is queued; deliver it the
// moment the composer unlocks so voice input is never silently dropped.
function flushPendingVoice() {
  if (!pendingVoiceText || disabled.value) return
  const msg = pendingVoiceText
  pendingVoiceText = null
  sendMessage(msg, true)
}

// Cancels the in-flight run (if any) and stops any reply audio. The run-cancel
// part is a no-op when nothing is streaming — safe to call unconditionally.
function cancelRun() {
  if (disabled.value) {
    wsSend({ type: 'cancel', session_id: currentSessionId.value })
    if (agentIdx >= 0) {
      const m = messages.value[agentIdx]
      m.thinking = false
      m.status = ''
      if (!m.text) m.text = 'Stopped.'
      m.meta = m.meta ? `${m.meta} · stopped` : 'stopped'
    }
    collapseTrace()
    resetRunTrackers()
    disabled.value = false
  }
  speakReplyOnDone = false
  abortStreamingSpeech()
  abortReadAloud()
}

// Late token/done events after a stop are ignored because agentIdx is reset to
// -1 (every message mutation in handleWsEvent is guarded by agentIdx >= 0).
function stop() {
  cancelRun()
  endHandsFree()
  flushPendingVoice()
}

function onKeydown(e) {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault()
    send()
  }
}

// ── Voice input (mic → /api/audio/transcribe → send) ────────────────────────
// One button cycles idle → recording → transcribing → idle. The transcript
// sends straight into the conversation as its own message (speak-and-go, like
// the messaging gateways) and never routes through the composer — a typed
// draft survives a voice message untouched. If a run is already streaming when
// transcription lands, the text queues and sends the moment the run finishes.
const recState = ref('idle') // 'idle' | 'starting' | 'recording' | 'transcribing'
let chatClosed = false
const recSeconds = ref(0)
let mediaRecorder = null
let captureVersion = 0
let transcription = null
let recTimer = null
let pendingVoiceText = null // transcript waiting out a streaming run
// A voice-initiated run has its reply read aloud on 'done'; typed sends never
// do. One run at a time (disabled gate), so a single flag is enough.
let speakReplyOnDone = false

let lastSpokenText = ''

// A follow-up can pick up the end of a reply. Match whole words in order
// and preserve short answers ("yes", "no") and non-Latin commands.
function isReplyEcho(text, reference = lastSpokenText) {
  const words = value => String(value).toLowerCase().match(/[\p{L}\p{M}\p{N}]+/gu) || []
  const heard = words(text)
  const reply = words(reference || '')
  if (heard.length < 3) return false
  return reply.some((_, i) => heard.every((word, j) => reply[i + j] === word))
}

// getUserMedia needs a secure context (https/localhost); hide the mic instead
// of showing a button that can only fail.
const micSupported =
  typeof navigator !== 'undefined' &&
  !!navigator.mediaDevices?.getUserMedia &&
  typeof MediaRecorder !== 'undefined'

const recClock = computed(() => {
  const m = Math.floor(recSeconds.value / 60)
  const s = String(recSeconds.value % 60).padStart(2, '0')
  return `${m}:${s}`
})

function recorderMime() {
  // Chrome/Firefox/Edge produce webm/opus; Safari only mp4. Whisper-style
  // endpoints accept both — the container is signaled via the upload filename.
  return (
    ['audio/webm;codecs=opus', 'audio/webm', 'audio/mp4'].find((m) =>
      MediaRecorder.isTypeSupported(m)
    ) || ''
  )
}

async function startRecording(mode = 'dictate') {
  if (recState.value !== 'idle' || wakeState.value === 'starting' || disabled.value) return
  const listener = wake?.running ? wake : null
  if (mode !== 'dictate' && !listener) return
  if (mode === 'dictate') stopSpeaking()
  const version = ++captureVersion
  recState.value = 'starting'
  let stream
  let context
  let cancelWatch
  let ackStarted = false
  let ackEndedAt = Infinity
  let possibleAckEcho = false
  const release = () => {
    if (mode === 'wake') stopPrompt()
    cancelWatch?.()
    clearInterval(recTimer)
    context?.close().catch(() => {})
    if (!listener) stream?.getTracks().forEach(track => track.stop())
  }
  try {
    // Unlock Web Audio in the button gesture, before the permission prompt.
    // Dictation also supports a manual stop on browsers without a meter.
    const Ctx = window.AudioContext || window.webkitAudioContext
    if (!listener && Ctx) {
      try {
        context = new Ctx()
        context.resume().catch(() => {})
      } catch { /* manual stop remains available */ }
    }
    stream = listener ? listener.stream : await openMicrophone()
    if (version !== captureVersion) {
      release()
      recState.value = 'idle'
      return
    }
    const mime = recorderMime()
    const recorder = mime ? new MediaRecorder(stream, { mimeType: mime }) : new MediaRecorder(stream)
    const chunks = []
    recorder.ondataavailable = ({ data }) => { if (data?.size) chunks.push(data) }
    recorder.onerror = () => {
      if (version !== captureVersion) return
      ++captureVersion
      toast('Audio recording was interrupted. Check the microphone and try again.', false)
      endHandsFree()
    }
    recorder.onstop = () => {
      release()
      mediaRecorder = null
      const blob = new Blob(chunks, { type: recorder.mimeType || chunks[0]?.type || 'audio/webm' })
      if (version !== captureVersion || !blob.size) {
        recState.value = 'idle'
        recSeconds.value = 0
        if (version === captureVersion) {
          toast('The microphone returned an empty recording.', false)
          endHandsFree()
        }
        return
      }
      transcribe(blob, mode, version, possibleAckEcho)
    }
    let analyser = listener?.analyser
    if (context && context.state !== 'suspended') {
      analyser = context.createAnalyser()
      analyser.fftSize = 1024
      context.createMediaStreamSource(stream).connect(analyser)
    }
    recorder.start()
    mediaRecorder = recorder
    recSeconds.value = 0
    recState.value = 'recording'
    recTimer = setInterval(() => { recSeconds.value++ }, 1000)
    if (mode === 'followup') listener.chime(true)
    if (mode === 'wake') {
      playWakeAck(() => { ackStarted = true }).catch(() => false).then(played => {
        ackEndedAt = performance.now()
        if (!played && version === captureVersion && recorder.state === 'recording') listener.chime()
      })
    }
    if (analyser) {
      const options = mode === 'followup'
        ? { ...FOLLOWUP_CAPTURE, noSpeechTicks: voiceTuning.value.followupTicks }
        : {}
      if (mode === 'followup') options.cueMs = 75
      if (mode === 'wake') {
        options.onSpeechStart = onsetAt => {
          // Echo cancellation is requested on the wake stream. Account for
          // residual speaker audio through the short acoustic tail as well.
          possibleAckEcho = ackStarted && onsetAt <= ackEndedAt + 180
          stopPrompt()
        }
      }
      // Explicit dictation stays available for manual stop on quiet inputs.
      if (mode === 'dictate') Object.assign(options, { noSpeechTicks: 150, maxMs: Infinity })
      cancelWatch = watchSpeech(analyser, hadSpeech => {
        stopRecording(!hadSpeech)
        if (!hadSpeech) {
          endHandsFree()
          if (mode !== 'followup') toast('No speech detected. Check the selected microphone and try again.', false)
        }
      }, options)
    }
  } catch (err) {
    release()
    mediaRecorder = null
    recState.value = 'idle'
    if (version === captureVersion) {
      endHandsFree()
      toast(err.message || 'Could not start audio recording.', false)
    }
  }
}

function stopRecording(cancel = false) {
  stopPrompt()
  if (cancel) {
    ++captureVersion
    transcription?.abort()
  }
  if (mediaRecorder?.state === 'recording') mediaRecorder.stop()
}

function cancelVoiceInput() {
  stopRecording(true)
  pendingVoiceText = null
  endHandsFree()
}

function uploadRecording(blob, signal) {
  const ext = blob.type.includes('mp4') ? 'mp4' : blob.type.includes('ogg') ? 'ogg' : 'webm'
  const fd = new FormData()
  fd.append('file', blob, `recording.${ext}`)
  return postForm('/audio/transcribe', fd, signal)
}

async function transcribe(blob, mode, version, possibleAckEcho) {
  recState.value = 'transcribing'
  transcription = new AbortController()
  try {
    const res = await uploadRecording(blob, transcription.signal)
    if (version !== captureVersion) return
    const transcript = (res.text || '').trim()
    const text = possibleAckEcho ? withoutWakeAck(transcript) : transcript
    if (res.error) {
      notifyBell(`Voice transcription failed: ${res.error}`, false)
      endHandsFree()
    } else if (!text) {
      if (!transcript) toast('No speech detected in the recording.', false)
      endHandsFree()
    } else if (mode === 'followup' && isReplyEcho(text)) {
      endHandsFree()
    } else if (disabled.value) {
      // A run is streaming — sending is blocked right now, so queue the
      // transcript; the done/error/stop handlers flush it as its own message.
      pendingVoiceText = pendingVoiceText ? `${pendingVoiceText} ${text}` : text
    } else {
      sendMessage(text, true)
    }
    // The self-echo reference only applies to the capture that just ended; once
    // we've applied the check, the spoken reply is stale for the next capture.
    lastSpokenText = ''
  } catch {
    if (version !== captureVersion) return
    notifyBell('Transcription failed — check the Voice Input settings.', false)
    endHandsFree()
  } finally {
    transcription = null
    recState.value = 'idle'
    recSeconds.value = 0
  }
}

// ── Wake word ("Hey Axon", rustpotter WASM) ─────────────────────────────────
// On-device keyword spotting (see lib/wakeword.js) — no Web Speech API. While
// enabled, one mic stream serves detection and recording. Detection starts the
// recorder immediately. A short spoken acknowledgment yields to the talker.
// When that spoken reply finishes naturally, follow-up mode briefly reopens
// the mic so the next command needs no wake word (see startFollowupCapture).
const wakeSupported = micSupported && wakeWordSupported
const wakeEnabled = ref(false)
const wakeState = ref('off') // 'off' | 'starting' | 'listening'
let wake = null

const showEnrollWake = ref(false)
function onWakeEnrolled() {
  showEnrollWake.value = false
  setWakeEnabled(true)
}

// ── Hands-free overlay (JARVIS-style orb) ────────────────────────────────────
// While a "Hey Axon" exchange is actively in progress — recording, waiting on
// the agent, or reading the reply aloud — the chat log and composer are
// covered by a full-panel animated orb instead: the point of hands-free is
// not staring at text. The exchange still writes into `messages` exactly as
// before, so scrolling back once the overlay closes shows the normal
// transcript. Manual typing and push-to-talk (mic button) never set this —
// only the two wake-triggered recording entry points do.
const handsFreeActive = ref(false)
const handsFreePhase = ref('listening') // 'listening' | 'thinking' | 'speaking'
// Orb-core tap hold: the reply is paused and the follow-up/wake capture window
// freezes, so one toggle holds whichever half of the exchange is live.
const handsFreePaused = ref(false)
// While held during a listening window: the capture was stopped, so a resume
// reopens a fresh one rather than trying to un-stop a MediaRecorder.
let listeningHeld = false
let followupTimer = null

// The mic ('listening') feeds the orb the wake stream's own AnalyserNode
// (wakeword.js) — a passive read that never touches playback. The 'speaking'
// phase is handled separately by speakSample() below (a decoded envelope, not
// an analyser), so orbAnalyser stays mic-only.
const orbAnalyser = computed(() =>
  handsFreeActive.value && handsFreePhase.value === 'listening' ? wake?.analyser || null : null
)

const handsFreeStatusText = computed(() => {
  if (handsFreePaused.value) return 'Paused — tap the orb to resume'
  return (
    { listening: 'Listening…', thinking: 'Thinking…', speaking: 'Axon is speaking…' }[handsFreePhase.value] || ''
  )
})

function endHandsFree() {
  stopPrompt()
  clearTimeout(followupTimer)
  followupTimer = null
  handsFreeActive.value = false
  handsFreePaused.value = false
  listeningHeld = false
  wake?.stopThinking()
  stopBargeMonitor()
  bargeCapture?.abort()
  bargeCapture = null
  // The exchange is over (natural speech end, dismissal, error, cancel, tab
  // hidden): popups are no longer suppressed.
  voiceModeActive.value = false
}

// ── Orb-core tap: hold / resume the exchange ─────────────────────────────────
// A playing reply pauses in place (browser <audio> resumes mid-sentence); an
// open listening window is stopped and reopened on resume. A held reply never
// reaches its natural-end callback, so the follow-up window simply doesn't open
// until resume — the two halves hold together off one toggle.
function toggleHandsFreePause() {
  if (!handsFreeActive.value) return
  if (handsFreePaused.value) resumeHandsFree()
  else pauseHandsFree()
}

function pauseHandsFree() {
  if (bargeCapture) handsFreePhase.value = 'speaking'
  bargeCapture?.abort()
  bargeCapture = null
  if (followupTimer !== null) {
    clearTimeout(followupTimer)
    followupTimer = null
    listeningHeld = true
  }
  handsFreePaused.value = true
  stopBargeMonitor()
  pauseReplyAudio() // no-op when nothing is playing
  if (recState.value === 'recording') {
    stopRecording(true) // discard — don't transcribe a half-spoken clip
    listeningHeld = true
  }
}

function resumeHandsFree() {
  handsFreePaused.value = false
  resumeReplyAudio()
  if (listeningHeld) {
    listeningHeld = false
    startFollowupCapture() // reopen a fresh listening window (chime + raised bar)
  }
  if (handsFreePhase.value === 'speaking' && bargeOn() && !handsFreePaused.value && !bargeCapture) startBargeMonitor()
}

// The overlay's close button: bail out of hands-free back to the normal chat
// view without turning "Hey Axon" off — cancels whatever turn is in flight
// (recording, the agent run, or the read-aloud) the same way the equivalent
// manual control would.
function dismissHandsFree() {
  cancelVoiceInput()
  if (disabled.value) stop()
  else stopSpeaking()
}

function onWakeDetected() {
  if (document.hidden || handsFreeActive.value || recState.value !== 'idle' ||
      disabled.value || speakingIdx.value >= 0 || !wake?.running) return
  handsFreeActive.value = true
  handsFreePhase.value = 'listening'
  lastSpokenText = ''
  startRecording('wake')
}

async function startWake() {
  if (!wakeSupported || chatClosed || document.hidden || recState.value !== 'idle' || wakeState.value !== 'off') return
  const listener = createWakeWord({
    onDetection: onWakeDetected,
    onError: message => {
      if (wake !== listener || chatClosed) return
      cancelVoiceInput()
      setWakeEnabled(false)
      notifyBell(message, false)
    },
    onState: state => { if (wake === listener) wakeState.value = state },
  })
  wake = listener
  wakeState.value = 'starting'
  try {
    await listener.start()
    if (listener.running) prefetchWakeAck()
  } catch (err) {
    if (wake !== listener || chatClosed) return
    wakeState.value = 'off'
    wakeEnabled.value = false
    endHandsFree()
    try {
      localStorage.setItem('axon-wake-word', '0')
    } catch {
      // storage unavailable — session-only state is fine
    }
    if (err instanceof WakeEnrollmentRequired) {
      showEnrollWake.value = true
    }
    toast(err?.message || 'Could not start the wake word listener. Try again.', false)
  }
}

function setWakeEnabled(on) {
  wakeEnabled.value = on
  try {
    localStorage.setItem('axon-wake-word', on ? '1' : '0')
  } catch {
    // storage unavailable — the toggle still works for this session
  }
  if (on) {
    startWake()
  } else {
    wake?.stop()
    endHandsFree()
  }
}

function toggleWake() {
  setWakeEnabled(!wakeEnabled.value)
}

async function restoreWakePreference() {
  if (!wakeSupported || localStorage.getItem('axon-wake-word') !== '1') return
  try {
    const permission = await navigator.permissions.query({ name: 'microphone' })
    if (permission.state === 'granted' && !chatClosed && !wake) {
      wakeEnabled.value = true
      startWake()
    }
  } catch {
    // Some browsers only expose microphone permission during a user gesture.
    // The wake button can start the listener on an explicit tap.
  }
}

// ── Follow-up mode ───────────────────────────────────────────────────────────
// After a wake-triggered reply finishes reading aloud, a soft chime plays and
// the mic reopens so the next command needs no "Hey Axon". Two guards keep
// bystanders out of the conversation: FOLLOWUP_CAPTURE raises the speech bar
// to ~2x normal (a voice close to the mic passes, people talking across the
// room don't) and allows ~5s to start answering; and a window that heard no
// qualifying speech is cancelled outright — nothing is transcribed, nothing is
// sent. The flag is armed only for auto-spoken voice replies (never manual
// read-aloud clicks) and cleared by stopSpeaking(), so a user stop also
// declines the follow-up.
let followupEligible = false

function followupClear() {
  return (
    wakeEnabled.value &&
    wake?.running &&
    !disabled.value &&
    handsFreeActive.value &&
    !handsFreePaused.value &&
    recState.value === 'idle' &&
    speakingIdx.value < 0 &&
    !document.hidden
  )
}

function startFollowupCapture() {
  if (handsFreePaused.value) {
    listeningHeld = true
    return
  }
  clearTimeout(followupTimer)
  // Let reply playback drain before sounding the next ready cue.
  followupTimer = setTimeout(() => {
    followupTimer = null
    if (!followupClear()) return
    handsFreePhase.value = 'listening'
    startRecording('followup')
  }, 250)
}

// ── Barge-in (talk over a reply to interrupt it) ─────────────────────────────
// Unlike the Android client this is NOT headset-gated: the hands-free mic is
// opened with the browser's echo cancellation on (see wakeword.js), which
// largely subtracts the reply's own audio out of the capture — so a loudness
// trigger on the mic analyser can fire on the user without the reply tripping
// it, even on speakers. It's still best with headphones. Safety net either way:
// a trigger pauses the reply and only commits if real words come back (a cough
// or leaked echo transcribes to nothing → resume). Off by default (toggle in
// the tuning panel).
const BARGE_ONSET_TICKS = 2 // ~120ms of loud mic (60ms ticks) before pausing
let bargeTimer = null
let bargeCapture = null

function bargeOn() {
  return voiceTuning.value.bargeEnabled === 1
}

function pauseReplyAudio() {
  if (streamingSpeech) streamingSpeech.pauseAudio()
  else if (readAloudSpeech) readAloudSpeech.pauseAudio()
  else if (synthUtterance) window.speechSynthesis.pause()
  else if (audioEl) {
    try {
      audioEl.pause()
    } catch {
      /* not started */
    }
  }
}

function resumeReplyAudio() {
  if (streamingSpeech) streamingSpeech.resumeAudio()
  else if (readAloudSpeech) readAloudSpeech.resumeAudio()
  else if (synthUtterance) window.speechSynthesis.resume()
  else if (audioEl) audioEl.play().catch(() => {})
}

function startBargeMonitor() {
  if (bargeTimer || !bargeOn() || !wake?.analyser) return
  const analyser = wake.analyser
  const onset = voiceTuning.value.bargeOnsetLevel / 1000
  let loud = 0
  bargeTimer = setInterval(() => {
    const rms = readLevel(analyser)
    if (rms > onset) loud++
    else loud = 0
    if (loud >= BARGE_ONSET_TICKS) {
      loud = 0
      onBargeTrigger()
    }
  }, 60)
}

function stopBargeMonitor() {
  clearInterval(bargeTimer)
  bargeTimer = null
}

// Record a short clip from the wake mic (echo-cancelled) until the user stops,
// transcribe it, and return the words — or '' when it was a cough / leaked echo
// / nothing (so the caller resumes the reply instead of interrupting it). Its
// own MediaRecorder + silence watch, separate from the push-to-talk state
// machine, so it never sends on its own.
async function captureBargeClip(signal) {
  const stream = wake?.stream
  const analyser = wake?.analyser
  if (!stream || !analyser) return ''
  const mime = recorderMime()
  const recorder = mime ? new MediaRecorder(stream, { mimeType: mime }) : new MediaRecorder(stream)
  const chunks = []
  recorder.ondataavailable = ({ data }) => { if (data?.size) chunks.push(data) }
  let hadSpeech = false
  const stop = () => { if (recorder.state === 'recording') recorder.stop() }
  recorder.start()
  const stopped = new Promise(resolve => { recorder.onstop = resolve })
  signal.addEventListener('abort', stop, { once: true })
  const cancelWatch = watchSpeech(analyser, heard => {
    hadSpeech = heard
    stop()
  }, { ...FOLLOWUP_CAPTURE, maxMs: 4000 })
  try {
    await stopped
  } finally {
    signal.removeEventListener('abort', stop)
    cancelWatch()
  }
  if (signal.aborted || !hadSpeech) return ''
  const blob = new Blob(chunks, { type: recorder.mimeType || 'audio/webm' })
  if (!blob.size) return ''
  const res = await uploadRecording(blob, signal)
  const text = (res.text || '').trim()
  return res.error || isReplyEcho(text, streamingSpeech?.full || lastSpokenText) ? '' : text
}

async function onBargeTrigger() {
  if (bargeCapture) return
  const capture = new AbortController()
  bargeCapture = capture
  stopBargeMonitor()
  pauseReplyAudio() // silence the reply so the capture isn't fighting it
  // Flip the orb to LISTENING for the capture — in this phase it reads the mic
  // analyser directly, so it's reactive to your voice, not a frozen SPEAKING.
  handsFreePhase.value = 'listening'
  const text = await captureBargeClip(capture.signal).catch(() => '')
  if (capture.signal.aborted) return
  bargeCapture = null
  if (!text) {
    // Cough / leaked echo / nothing — resume the reply and keep listening.
    resumeReplyAudio()
    handsFreePhase.value = 'speaking'
    if (handsFreeActive.value) startBargeMonitor()
    return
  }
  // Real interruption: it IS the next command. Abandon the interrupted run so
  // its tail can't pollute the new one, stop its audio, and send the words as a
  // fresh voice turn (which supersedes the old run server-side). No explicit
  // cancel — that would make the server emit an empty "done" that aborts the new
  // reply (the bug fixed on Android).
  if (currentRunId) abandonedRuns.add(currentRunId)
  stopSpeaking()
  currentRunId = null
  disabled.value = false
  handsFreePhase.value = 'thinking'
  sendMessage(text, true)
}

// A brief blur — a pulled-down notification shade, the app switcher, a
// lock-then-immediate-unlock — fires 'hidden' too, and tearing hands-free down
// on it is exactly the "it just stopped even though I didn't touch anything"
// the user hit on mobile. Only release the mic if the page stays hidden past a
// short grace window; a quick return cancels the teardown and resumes seamlessly.
let hiddenTimer = null
const HIDDEN_GRACE_MS = 2500
function onVisibilityChange() {
  if (!wakeEnabled.value) return
  if (document.hidden) {
    clearTimeout(hiddenTimer)
    hiddenTimer = setTimeout(() => {
      hiddenTimer = null
      if (!document.hidden) return // came back during the grace window
      // Genuinely backgrounded: release the mic (OS indicator off, battery
      // spared). Listening resumes when the tab returns.
      if (handsFreeActive.value || recState.value === 'recording' && wake?.running) cancelVoiceInput()
      wake?.stop()
      endHandsFree()
    }, HIDDEN_GRACE_MS)
  } else {
    clearTimeout(hiddenTimer)
    hiddenTimer = null
    if (wakeState.value === 'off') startWake()
  }
}

// ── Read aloud (server TTS first, browser speech synthesis fallback) ────────
// toggleSpeak tries the configured tts.* endpoint (POST /audio/speech → audio
// blob → playback); when TTS is unconfigured (503), the provider errors or
// rate-limits (502), the network fails, or autoplay is blocked, it falls back
// to the browser's built-in speechSynthesis — the original zero-config path.
const ttsSupported = typeof window !== 'undefined' && 'speechSynthesis' in window
const audioSupported = typeof Audio !== 'undefined'
const canSpeak = ttsSupported || audioSupported
const speakingIdx = ref(-1)
let speakSeq = 0 // bumping this invalidates any in-flight synthesis
let audioEl = null
let audioUrl = null
let synthUtterance = null // pinned: Chrome goes silent if the utterance is GC'd
let ttsFailureToasted = false // explain a dead tts.* config once, not per click
let streamingSpeech = null // active per-sentence streamed read-aloud (voice replies)

// The reply audio the orb reacts to during 'speaking': the <audio> currently
// making sound and its decoded RMS envelope. speakSample() (passed to VoiceOrb)
// reads the envelope at the element's live currentTime, so the orb tracks what
// is audible. Nothing here touches the playback path — the envelope is decoded
// separately (lib/audioLevel.js) — so it can never mute the reply.
let speakEl = null
let speakEnv = null
// Fallback level for the brief window after a new sentence starts playing
// but before buildTtsEnvelope's decode resolves (attachSpeakEnvelope sets
// speakEl immediately, speakEnv arrives async). Without this, speakSample()
// reported "nothing playing" for that window, reading to the orb as the
// reply going briefly silent between sentences. Carrying the last real
// reading forward instead means only the very first sentence of a session
// (before any envelope has ever resolved) sees the gap.
let lastPlayRms = 0

function speakSample() {
  if (!speakEl) return null // nothing assigned to play — genuinely silent
  if (!speakEnv) return lastPlayRms // playing, but this sentence's envelope isn't decoded yet
  const level = speakEnv.level(speakEl.currentTime)
  lastPlayRms = level
  return level
}

function clearSpeakEnvelope() {
  speakEl = null
  speakEnv = null
  lastPlayRms = 0
}

// Attach the reactive envelope for a reply element: point the orb at it now,
// then decode in the background and swap the envelope in once ready (so the
// element never waits on the decode). No-op outside hands-free.
function attachSpeakEnvelope(el, blob) {
  if (!handsFreeActive.value) return
  speakEl = el
  speakEnv = null
  buildTtsEnvelope(blob).then((env) => {
    if (speakEl === el) speakEnv = env // still the current element
  })
}

// Hands-free orb phase follows the two state machines it's already wired
// into rather than being set from every call site by hand: recState covers
// listening/thinking, speakingIdx covers speaking. Both watchers are no-ops
// unless a wake-triggered exchange is actually active.
watch(recState, (state) => {
  if (state === 'idle' && wakeEnabled.value && wakeState.value === 'off') startWake()
  if (!handsFreeActive.value) return
  if (state === 'recording') handsFreePhase.value = 'listening'
  else if (state === 'transcribing') handsFreePhase.value = 'thinking'
})
// The 'speaking' phase is NOT driven from speakingIdx (which is set the moment a
// reply is QUEUED — before the synth round-trip and any sound — which made the
// label lead the voice). It's flipped from the actual audio-start events below
// via markSpeaking(), so the label lands with the first word, matching the
// Android client.
function markSpeaking(idx) {
  if (handsFreeActive.value && speakingIdx.value === idx) handsFreePhase.value = 'speaking'
}
// Leaving 'speaking' (or the orb going away) retires the reply envelope so a
// later phase can't sample a stale, finished element. The THINKING "still here"
// shimmer (wakeword.js) runs for exactly the thinking phase of an active
// exchange, so a hands-free user isn't left waiting on silence.
watch(handsFreePhase, (phase) => {
  if (phase !== 'speaking') clearSpeakEnvelope()
  if (phase === 'thinking' && handsFreeActive.value) wake?.startThinking()
  else wake?.stopThinking()
  // Barge monitor listens for an interruption only while a reply is playing.
  if (phase === 'speaking' && handsFreeActive.value && bargeOn() && !handsFreePaused.value && !bargeCapture) startBargeMonitor()
  else if (phase !== 'speaking') stopBargeMonitor()
})

// True when a sentence fragment is worth synthesizing: it must contain at
// least one letter or number, so emoji-only or pure-punctuation fragments
// ("🎉", "* * *") can't reach an engine and read as garbage (or trip the
// fallback logic with a weird failure).
function speakableFragment(s) {
  return !!s && /[\p{L}\p{N}]/u.test(s)
}

function releaseAudio() {
  if (audioEl) {
    audioEl.onended = null
    audioEl.onerror = null
    audioEl.pause()
    audioEl = null
  }
  if (audioUrl) {
    URL.revokeObjectURL(audioUrl)
    audioUrl = null
  }
}

function stopSpeaking() {
  followupEligible = false
  abortStreamingSpeech()
  abortReadAloud()
  speakSeq += 1
  releaseAudio()
  clearSpeakEnvelope()
  if (ttsSupported) window.speechSynthesis.cancel()
  synthUtterance = null
  speakingIdx.value = -1
}

// Shared reply playback for a synthesized server-TTS blob: wires the
// hands-free orb envelope and the natural-end/error handlers, then plays. Only
// a played-to-the-end reply may open the follow-up window; an error never does.
async function playReplyBlob(idx, blob) {
  audioUrl = URL.createObjectURL(blob)
  audioEl = new Audio(audioUrl)
  // Drive the hands-free orb from this reply's decoded envelope.
  attachSpeakEnvelope(audioEl, blob)
  audioEl.onplaying = () => markSpeaking(idx)
  audioEl.onended = () => {
    if (speakingIdx.value !== idx) return
    const followup = followupEligible
    stopSpeaking()
    if (followup) {
      handsFreePhase.value = 'thinking'
      startFollowupCapture()
    } else {
      endHandsFree()
    }
  }
  audioEl.onerror = () => {
    if (speakingIdx.value === idx) stopSpeaking()
    endHandsFree()
  }
  await audioEl.play()
}

// ── Voice tuning (per-device, localStorage — see voiceTuning.js) ────────────
const voiceTuning = ref(loadVoiceTuning())
const tuningOpen = ref(false)

function applyVoiceTuning() {
  saveVoiceTuning(voiceTuning.value)
}

function resetVoiceTuning() {
  voiceTuning.value = { ...VOICE_TUNING_DEFAULTS }
  applyVoiceTuning()
}

// Today's zero-config path, now the fallback: the browser's built-in voice.
// Chrome needs three workarounds to actually make sound: speak() issued in the
// same tick as cancel() is silently dropped (hence the delay), an utterance
// with no live reference can be GC'd mid-sentence, and the queue sometimes
// comes back from cancel() stuck in the paused state.
function speakWithSynthesis(idx, text) {
  // Browser voice exposes no decodable audio — retire any server-TTS envelope
  // so the orb uses its synthetic talking pulse instead of a stale element.
  clearSpeakEnvelope()
  if (!ttsSupported) {
    if (speakingIdx.value === idx) speakingIdx.value = -1
    endHandsFree()
    return
  }
  const synth = window.speechSynthesis
  synth.cancel()
  const u = new SpeechSynthesisUtterance(text)
  synthUtterance = u
  // Browser voice: the label flips to SPEAKING when the utterance actually
  // starts, same as the server-audio path.
  u.onstart = () => markSpeaking(idx)
  // Split handlers for the same reason as the audio element: only a natural
  // end may open the follow-up window, never an error or a user stop.
  u.onend = () => {
    if (synthUtterance !== u) return
    synthUtterance = null
    if (speakingIdx.value === idx) {
      speakingIdx.value = -1
      const followup = followupEligible
      followupEligible = false
      if (followup) {
        // Neutral "thinking" until the follow-up mic actually reopens (a
        // ~550ms gap of chime + settle) — a bare fake "speaking" pulse with
        // nothing left to say would read as stuck, not alive.
        handsFreePhase.value = 'thinking'
        startFollowupCapture()
      } else {
        endHandsFree()
      }
    }
  }
  u.onerror = () => {
    if (synthUtterance !== u) return
    synthUtterance = null
    followupEligible = false
    if (speakingIdx.value === idx) speakingIdx.value = -1
    endHandsFree()
  }
  const seq = speakSeq
  setTimeout(() => {
    if (seq !== speakSeq) return
    synth.speak(u)
    if (handsFreePaused.value) synth.pause()
    else synth.resume()
  }, 150)
}

async function toggleSpeak(idx) {
  if (!canSpeak) return
  if (speakingIdx.value === idx) {
    stopSpeaking()
    return
  }
  stopSpeaking()
  const text = plainTextForSpeech(messages.value[idx]?.text)
  if (!text) return
  speakingIdx.value = idx
  // Remember the reply we're about to speak so a capture that echoes it back
  // can be recognized during the follow-up window.
  lastSpokenText = text

  if (audioSupported) {
    // Stream the finished reply through the same sentence-splitting playback
    // the live token stream uses: each sentence synthesizes on its own, so
    // speech starts after one sentence instead of after the whole reply
    // (a long one-blob request used to take minutes or time out entirely).
    readAloudSpeech = new StreamingSpeech(
      idx,
      () => {
        // Natural end — same terminal bookkeeping as playReplyBlob.
        const followup = followupEligible
        stopSpeaking()
        if (followup) {
          handsFreePhase.value = 'thinking'
          startFollowupCapture()
        } else {
          endHandsFree()
        }
      },
      (whole) => {
        // Neither the local engine nor server TTS worked → browser voice.
        const text = plainTextForSpeech(whole)
        if (!text) {
          stopSpeaking()
          return
        }
        lastSpokenText = text
        speakingIdx.value = idx
        speakWithSynthesis(idx, text)
      },
    )
    readAloudSpeech.append(text)
    readAloudSpeech.finish()
    return
  }
  speakWithSynthesis(idx, text)
}

// Read-aloud of an already-finished message, when not using the live stream.
// Kept separate from `streamingSpeech` (the live voice-reply stream) so the two
// can never fight over one controller; stopSpeaking tears both down.
let readAloudSpeech = null
function abortReadAloud() {
  if (!readAloudSpeech) return
  const s = readAloudSpeech
  readAloudSpeech = null
  s.abort()
  // Mirror abortStreamingSpeech: a torn-down read-aloud must not leave its
  // message marked as the one speaking (it gates followupClear() and the orb).
  if (speakingIdx.value === s.idx) speakingIdx.value = -1
}

// ── Streaming read-aloud (spoken while the reply is still being written) ─────
// A voice reply is spoken as it generates, not after: reply tokens are split
// into sentences and each is synthesized (server TTS) and played back-to-back,
// so the first sentence is heard while the rest is still streaming — the same
// design as the Android client's StreamingTts. Time-to-first-audio drops from
// "synthesize the whole reply" to "synthesize one sentence". Server TTS only;
// if it is unavailable for the whole reply we defer to the browser voice when
// generation finishes (instant, no per-sentence benefit lost), never silent.

// Index just past the first sentence boundary in [s], or -1 if none yet — a
// direct port of the Android StreamingTts splitter so both clients chunk the
// same way (`. ` `! ` `? ` or a newline, trailing quotes/brackets included).
function nextSpeechBoundary(s) {
  const n = s.length
  for (let i = 0; i < n; i++) {
    const c = s[i]
    if (c === '\n' || c === '\r') return i + 1
    if (c === '.' || c === '!' || c === '?') {
      let j = i + 1
      while (j < n && !/\s/.test(s[j])) {
        const cj = s[j]
        if (cj !== '"' && cj !== "'" && cj !== ']' && cj !== ')' && cj !== '”' && cj !== '’') break
        j++
      }
      if (j < n && /\s/.test(s[j])) return j + 1
      if (j >= n) return -1 // boundary at the tail — flushed by finish()
    }
  }
  return -1
}

class StreamingSpeech {
  constructor(idx, onNaturalEnd, onFallback) {
    this.idx = idx
    this.onNaturalEnd = onNaturalEnd // fired once playback drains naturally
    this.onFallback = onFallback // (fullText) => browser-voice the whole reply
    this.buf = '' // undrained text still being split into sentences
    this.full = '' // every token, for the fallback voice
    this.pending = [] // complete sentences awaiting synthesis
    this.playQueue = [] // synthesized blob URLs awaiting playback
    this.synthing = false
    this.playing = false
    this.finished = false // finish() called (no more tokens)
    this.aborted = false
    this.ended = false
    this.fellBack = false
    this.serverDown = false // server TTS failed → collect text, browser voice later
    this.anyServer = false // at least one sentence synthesized by the server
    this.curAudio = null
    this.curUrl = null
    this.fetchAbort = null
    this.paused = false // barge hold — no new sentence starts; current one resumes in place
  }

  hasContent() {
    return this.full.trim().length > 0
  }

  // Barge hold: pause the sentence in progress (a browser <audio> resumes from
  // where it paused, so unlike the Android client this can resume mid-sentence)
  // and don't start the next one. Newly-synthesized sentences keep queuing.
  pauseAudio() {
    this.paused = true
    if (this.curAudio) {
      try {
        this.curAudio.pause()
      } catch {
        /* not started */
      }
    }
  }

  resumeAudio() {
    this.paused = false
    if (this.curAudio) this.curAudio.play().catch(() => {})
    else this.startPlaybackIfIdle()
  }

  append(token) {
    if (this.aborted || this.finished || !token) return
    this.full += token
    if (this.serverDown) return // keep only the full text for the browser voice
    this.buf += token
    let i
    while ((i = nextSpeechBoundary(this.buf)) >= 0) {
      const sentence = this.buf.slice(0, i).trim()
      this.buf = this.buf.slice(i)
      if (speakableFragment(sentence)) this.pending.push(sentence)
    }
    this.pumpSynth()
  }

  finish() {
    if (this.aborted || this.finished) return
    this.finished = true
    if (this.serverDown) {
      this.doFallback()
      return
    }
    const tail = this.buf.trim()
    this.buf = ''
    if (speakableFragment(tail)) this.pending.push(tail)
    this.pumpSynth()
    this.maybeFinish()
  }

  abort() {
    if (this.aborted) return
    this.aborted = true
    this.pending = []
    if (this.fetchAbort) {
      try {
        this.fetchAbort.abort()
      } catch {
        /* already settled */
      }
      this.fetchAbort = null
    }
    this.stopCurrentAudio()
    for (const item of this.playQueue) URL.revokeObjectURL(item.url)
    this.playQueue = []
  }

  stopCurrentAudio() {
    if (this.curAudio) {
      this.curAudio.onended = null
      this.curAudio.onerror = null
      try {
        this.curAudio.pause()
      } catch {
        /* not started */
      }
      this.curAudio = null
    }
    if (this.curUrl) {
      URL.revokeObjectURL(this.curUrl)
      this.curUrl = null
    }
  }

  async pumpSynth() {
    if (this.synthing || this.aborted || this.serverDown) return
    this.synthing = true
    while (this.pending.length && !this.aborted && !this.serverDown) {
      const sentence = this.pending.shift()
      let ok = false
      // Local native engine first (this device, if running). A miss — no
      // daemon, timeout, engine error — falls through to the server below.
      // The engine gets markdown-stripped text (the server strips its own).
      this.fetchAbort = new AbortController()
      const local = await synthLocal(plainTextForSpeech(sentence), { signal: this.fetchAbort.signal })
      this.fetchAbort = null
      if (this.aborted) return
      if (local) {
        ok = true
        this.anyServer = true
        // Keep the blob so playback can decode its orb envelope (see
        // attachSpeakEnvelope); the URL is what the <audio> element plays.
        this.playQueue.push({ url: URL.createObjectURL(local), blob: local })
        this.startPlaybackIfIdle()
      }
      if (!ok) {
        try {
          this.fetchAbort = new AbortController()
          const res = await postRaw('/audio/speech', { text: sentence }, this.fetchAbort.signal)
          this.fetchAbort = null
          if (this.aborted) return
          const type = res.headers.get('content-type') || ''
          if (res.ok && type.startsWith('audio/')) {
            const blob = await res.blob()
            if (this.aborted) return
            this.anyServer = true
            // Keep the blob so playback can decode its orb envelope (see
            // attachSpeakEnvelope); the URL is what the <audio> element plays.
            this.playQueue.push({ url: URL.createObjectURL(blob), blob })
            this.startPlaybackIfIdle()
            ok = true
          }
        } catch {
          this.fetchAbort = null
          if (this.aborted) return
        }
      }
      // First failure with no server audio yet: stop trying and speak the whole
      // reply with the browser voice once it finishes (matches the whole-blob
      // path and the Android client). A failure after some audio already played
      // just drops that one sentence and keeps streaming.
      if (!ok && !this.anyServer) {
        this.serverDown = true
        this.pending = []
        break
      }
    }
    this.synthing = false
    if (this.serverDown && this.finished) {
      this.doFallback()
      return
    }
    this.maybeFinish()
  }

  startPlaybackIfIdle() {
    if (!this.playing && !this.aborted && !this.paused) this.playNext()
  }

  playNext() {
    if (this.aborted || this.paused) return
    const item = this.playQueue.shift()
    if (item === undefined) {
      this.playing = false
      this.maybeFinish()
      return
    }
    const { url, blob } = item
    this.playing = true
    const el = new Audio(url)
    this.curAudio = el
    this.curUrl = url
    attachSpeakEnvelope(el, blob) // drive the hands-free orb from this sentence
    if (speakingIdx.value !== this.idx) speakingIdx.value = this.idx
    let advanced = false
    const advance = () => {
      if (advanced) return
      advanced = true
      if (this.curUrl === url) {
        URL.revokeObjectURL(url)
        this.curUrl = null
      }
      if (this.curAudio === el) this.curAudio = null
      this.playNext()
    }
    // Flip the label to SPEAKING when sound actually starts, not when the
    // element is queued — the reply stays in THINKING until this fires.
    el.onplaying = () => markSpeaking(this.idx)
    el.onended = advance
    el.onerror = advance
    // Autoplay is permitted here — playback only starts for a reply the user
    // asked for by voice — but a rejected/decoded-badly chunk is just skipped.
    el.play().catch(() => advance())
  }

  maybeFinish() {
    if (this.aborted || this.ended || this.fellBack || !this.finished) return
    if (this.synthing || this.pending.length || this.playing || this.playQueue.length) return
    if (this.anyServer) {
      this.ended = true
      this.aborted = true
      this.onNaturalEnd()
    } else {
      this.doFallback()
    }
  }

  doFallback() {
    if (this.fellBack) return
    this.fellBack = true
    this.aborted = true
    this.stopCurrentAudio()
    for (const item of this.playQueue) URL.revokeObjectURL(item.url)
    this.playQueue = []
    this.onFallback(this.full)
  }
}

// Build a controller bound to the [idx] agent bubble, wiring its two terminal
// callbacks into the same follow-up / self-echo bookkeeping toggleSpeak uses.
function makeStreamingSpeech(idx) {
  return new StreamingSpeech(
    idx,
    () => {
      // Natural end: the whole reply played out via server TTS.
      const followup = followupEligible
      followupEligible = false
      lastSpokenText = plainTextForSpeech(messages.value[idx]?.text)
      speakingIdx.value = -1
      streamingSpeech = null
      if (followup) {
        handsFreePhase.value = 'thinking'
        startFollowupCapture()
      } else {
        endHandsFree()
      }
    },
    (whole) => {
      // Server TTS never worked for this reply — speak it all with the browser
      // voice (speakWithSynthesis fires the follow-up from its own onend).
      streamingSpeech = null
      const text = plainTextForSpeech(whole)
      if (!text) {
        speakingIdx.value = -1
        followupEligible = false
        endHandsFree()
        return
      }
      lastSpokenText = text
      speakingIdx.value = idx
      speakWithSynthesis(idx, text)
    },
  )
}

// Tear down any active streamed reply without firing its terminal callbacks
// (a new send, a stop, an error, or a manual stopSpeaking took over).
function abortStreamingSpeech() {
  if (!streamingSpeech) return
  const idx = streamingSpeech.idx
  streamingSpeech.abort()
  streamingSpeech = null
  if (speakingIdx.value === idx) speakingIdx.value = -1
}

function onWindowKeydown(e) {
  // Escape dismisses the mobile history drawer before anything else.
  if (e.key === 'Escape' && historyOpen.value) {
    e.preventDefault()
    historyOpen.value = false
    return
  }
  // Escape discards an in-progress recording before it ever reaches the
  // transcriber; checked before the run-stop branch so recording wins.
  if (e.key === 'Escape' && recState.value !== 'idle') {
    e.preventDefault()
    cancelVoiceInput()
    return
  }
  // Escape stops the current run while the chat page is visible.
  if (e.key === 'Escape' && disabled.value && inputEl.value && inputEl.value.offsetParent !== null) {
    e.preventDefault()
    stop()
    return
  }
  const active = document.activeElement
  const typingElsewhere =
    active &&
    active !== inputEl.value &&
    (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA' || active.isContentEditable)
  if (
    !disabled.value &&
    inputEl.value &&
    inputEl.value.offsetParent !== null && // chat page actually visible
    document.activeElement !== inputEl.value &&
    !typingElsewhere &&
    !e.ctrlKey &&
    !e.metaKey &&
    !e.altKey &&
    e.key.length === 1
  ) {
    inputEl.value.focus()
  }
}

// App.vue owns the socket now (the bell needs it on every page); this page just
// adds its own handler for run-scoped events.
let unsubscribeWs = null

onMounted(async () => {
  unsubscribeWs = subscribe(handleWsEvent)
  window.addEventListener('keydown', onWindowKeydown)
  document.addEventListener('visibilitychange', onVisibilityChange)
  // Detect an optional local native TTS service once per visit, so the first
  // spoken reply doesn't pay the probe.
  probeLocal()

  // Every visit starts in a fresh conversation; past threads stay reachable
  // from the sidebar.
  newChat()
  restoreWakePreference()
  await loadConversations()

  nextTick(() => {
    focusComposer()
    adjustInputHeight()
    scrollBottom()
  })
})

onUnmounted(() => {
  chatClosed = true
  unsubscribeWs?.()
  window.removeEventListener('keydown', onWindowKeydown)
  document.removeEventListener('visibilitychange', onVisibilityChange)
  clearTimeout(hiddenTimer)
  clearRunWatchdog()
  cancelVoiceInput()
  wake?.stop()
  clearInterval(recTimer)
  stopSpeaking()
  toastsSuppressed.value = false
})

watch(messages, () => scrollBottom(), { deep: true })
// Voice exchanges suppress toast popups so audio isn't interrupted; the
// notification bell still records them (notifyBell / pushWsNotification are
// independent of toastsSuppressed).
watch(voiceModeActive, (on) => {
  toastsSuppressed.value = on
})
watch(wsStatus, (s) => {
  // If the socket drops mid-run the 'done' event never arrives (the server
  // binds the run to the old socket and won't redeliver on reconnect); unlock
  // the input, recover hands-free, and mark the response interrupted instead of
  // spinning forever. Only fires when onclose actually fired — a half-open
  // socket that never closes is caught by the run watchdog instead.
  if (s === 'disconnected' && disabled.value) {
    abandonRun('Connection lost before a response arrived. Please try again.', 'interrupted — connection lost')
  }
})
watch(input, () => nextTick(adjustInputHeight))
watch(disabled, (newVal) => {
  if (!newVal) {
    setTimeout(() => {
      focusComposer()
      adjustInputHeight()
    }, 10)
  }
})
</script>

<template>
  <div class="chat-workspace">
    <aside
      aria-label="Conversation history"
      class="conv-pane"
      :class="{ open: historyOpen }"
    >
      <div class="conv-drawer-head">
        <span>Conversations</span>
        <button
          class="conv-drawer-close"
          type="button"
          title="Close history"
          @click="historyOpen = false"
        >
          <svg
            width="18"
            height="18"
            viewBox="0 0 24 24"
            fill="none"
            xmlns="http://www.w3.org/2000/svg"
            aria-hidden="true"
          >
            <path
              d="M18 6 6 18M6 6l12 12"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
            />
          </svg>
        </button>
      </div>
      <button
        class="conv-new"
        type="button"
        title="Start a new conversation"
        @click="newChat"
      >
        <svg
          width="16"
          height="16"
          viewBox="0 0 24 24"
          fill="none"
          xmlns="http://www.w3.org/2000/svg"
          aria-hidden="true"
        >
          <path
            d="M12 5v14M5 12h14"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
          />
        </svg>
        <span>New chat</span>
      </button>

      <SearchInput
        v-model="historySearch"
        :autofocus="false"
        class="conv-search"
        placeholder="Search chat history…"
      />

      <div class="conv-list">
        <p
          v-if="sidebarConversations.length === 0"
          class="conv-empty"
        >
          {{ historySearch.trim() ? 'No conversations match your search.' : 'No conversations yet.' }}
        </p>
        <div
          v-for="c in sidebarConversations"
          :key="c.id"
          class="conv-item"
          :class="{ active: c.id === currentSessionId }"
        >
          <input
            v-if="renamingId === c.id"
            ref="renameEl"
            v-model="renameText"
            class="conv-rename"
            maxlength="60"
            @click.stop
            @dblclick.stop
            @mousedown.stop
            @keydown.enter.prevent="commitRename(c)"
            @keydown.esc.prevent="cancelRename"
            @blur="commitRename(c)"
          >
          <button
            v-else
            type="button"
            class="conv-item-text"
            @click="openConversation(c.id)"
          >
            <span
              class="conv-title"
              title="Double-click to rename"
              @dblclick.stop="startRename(c)"
            >{{ c.title || 'New chat' }}</span>
            <span
              v-if="c.snippet"
              class="conv-snippet"
            >
              <template
                v-for="(seg, i) in highlightSegments(c.snippet)"
                :key="i"
              ><mark v-if="seg.mark">{{ seg.text }}</mark><template v-else>{{ seg.text }}</template></template>
            </span>
          </button>
          <button
            class="conv-edit"
            type="button"
            title="Rename conversation"
            @click.stop="startRename(c)"
          >
            <svg
              width="15"
              height="15"
              viewBox="0 0 24 24"
              fill="none"
              xmlns="http://www.w3.org/2000/svg"
              aria-hidden="true"
            >
              <path
                d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7.5 18.5 3 20l1.5-4.5Z"
                stroke="currentColor"
                stroke-width="1.7"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>
          <button
            class="conv-del"
            type="button"
            title="Delete conversation"
            @click.stop="removeConversation(c.id)"
          >
            <svg
              width="15"
              height="15"
              viewBox="0 0 24 24"
              fill="none"
              xmlns="http://www.w3.org/2000/svg"
              aria-hidden="true"
            >
              <path
                d="M4 7h16M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12"
                stroke="currentColor"
                stroke-width="1.7"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>
        </div>
      </div>
    </aside>

    <div
      v-if="historyOpen"
      class="conv-overlay"
      @click="historyOpen = false"
    />

    <div class="chat-layout">
      <div class="chat-mobile-bar">
        <button
          class="chat-mobile-btn"
          type="button"
          @click="historyOpen = true"
        >
          <svg
            width="16"
            height="16"
            viewBox="0 0 24 24"
            fill="none"
            xmlns="http://www.w3.org/2000/svg"
            aria-hidden="true"
          >
            <path
              d="M3 12a9 9 0 1 0 2.6-6.4L3 8"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
            <path
              d="M3 3v5h5"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
            <path
              d="M12 7.5V12l3 2"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
            />
          </svg>
          <span>History</span>
        </button>
        <button
          class="chat-mobile-btn chat-mobile-new"
          type="button"
          @click="newChat"
        >
          <svg
            width="16"
            height="16"
            viewBox="0 0 24 24"
            fill="none"
            xmlns="http://www.w3.org/2000/svg"
            aria-hidden="true"
          >
            <path
              d="M12 5v14M5 12h14"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
            />
          </svg>
          <span>New chat</span>
        </button>
      </div>

      <div
        v-if="handsFreeActive"
        class="handsfree-overlay"
        title="Tap the orb to pause; tap outside to close"
        @click="dismissHandsFree"
      >
        <button
          class="handsfree-close"
          type="button"
          title="Close (keeps “Hey Axon” listening)"
          @click.stop="dismissHandsFree"
        >
          <svg
            width="18"
            height="18"
            viewBox="0 0 24 24"
            fill="none"
            xmlns="http://www.w3.org/2000/svg"
            aria-hidden="true"
          >
            <path
              d="M18 6 6 18M6 6l12 12"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
            />
          </svg>
        </button>
        <VoiceOrb
          :phase="handsFreePhase"
          :analyser="orbAnalyser"
          :speak-sample="speakSample"
          :paused="handsFreePaused"
          class="handsfree-orb-tap"
          @click.stop="toggleHandsFreePause"
        />
        <div class="handsfree-status">
          {{ handsFreeStatusText }}
        </div>
      </div>

      <div
        ref="messagesEl"
        class="chat-messages"
        @click="onSecureLinkClick"
      >
        <div
          v-if="messages.length === 0"
          class="chat-welcome"
        >
          <div class="conversation-cover">
            <div class="cover-copy">
              <h1>What are we working on?</h1>
              <p>Ask Axon a question or start with one of these tasks.</p>
            </div>
          </div>
          <div
            class="chat-starter-grid"
            aria-label="Suggested prompts"
          >
            <button
              v-for="prompt in starterPrompts"
              :key="prompt.topic"
              type="button"
              class="chat-starter-btn"
              :title="prompt.text"
              @click="useStarterPrompt(prompt.text)"
            >
              <span class="starter-topic">{{ prompt.topic }}</span>
              <span class="starter-title">{{ prompt.title }}</span>
            </button>
          </div>
        </div>

        <template v-else>
          <template
            v-for="(msg, idx) in messages"
            :key="idx"
          >
            <div
              v-if="msg.role === 'trace'"
              v-show="msg.trace.length > 0"
              class="tool-trace"
            >
              <button
                class="trace-toggle"
                type="button"
                @click="msg.collapsed = !msg.collapsed"
              >
                <span
                  class="trace-chevron"
                  :class="{ open: !msg.collapsed }"
                >▸</span>
                Reasoning · {{ msg.trace.length }} step{{ msg.trace.length === 1 ? '' : 's' }}
              </button>
              <div
                v-show="!msg.collapsed"
                class="trace-items"
              >
                <div
                  v-for="(item, i) in msg.trace"
                  :key="i"
                  class="tool-trace-item"
                >
                  <span :style="{ color: item.color }">{{ item.text }}</span>
                </div>
              </div>
            </div>

            <div
              v-else-if="msg.role === 'user'"
              class="chat-msg user"
              :class="{ 'no-anim': msg.noAnim }"
            >
              <div class="chat-bubble">
                {{ msg.text }}
              </div>
            </div>

            <div
              v-else-if="msg.role === 'agent'"
              class="chat-msg agent"
              :class="{ 'no-anim': msg.noAnim }"
            >
              <div class="chat-bubble">
                <span
                  v-if="msg.thinking"
                  class="thinking-indicator"
                >{{ msg.status || 'Thinking...' }}</span>
                <span
                  class="chat-markdown"
                  v-html="renderMarkdown(msg.text)"
                />
              </div>
              <div
                v-if="msg.meta || (canSpeak && msg.text && !msg.thinking)"
                class="chat-meta"
              >
                <button
                  v-if="canSpeak && msg.text && !msg.thinking"
                  class="msg-speak"
                  :class="{ speaking: speakingIdx === idx }"
                  type="button"
                  :title="speakingIdx === idx ? 'Stop reading' : 'Read aloud'"
                  @click="toggleSpeak(idx)"
                >
                  <svg
                    v-if="speakingIdx !== idx"
                    width="14"
                    height="14"
                    viewBox="0 0 24 24"
                    fill="none"
                    xmlns="http://www.w3.org/2000/svg"
                    aria-hidden="true"
                  >
                    <path
                      d="M11 5 6 9H3v6h3l5 4V5Z"
                      stroke="currentColor"
                      stroke-width="1.8"
                      stroke-linejoin="round"
                    />
                    <path
                      d="M15.5 8.5a5 5 0 0 1 0 7"
                      stroke="currentColor"
                      stroke-width="1.8"
                      stroke-linecap="round"
                    />
                    <path
                      d="M18.5 6a9 9 0 0 1 0 12"
                      stroke="currentColor"
                      stroke-width="1.8"
                      stroke-linecap="round"
                    />
                  </svg>
                  <svg
                    v-else
                    width="14"
                    height="14"
                    viewBox="0 0 24 24"
                    fill="none"
                    xmlns="http://www.w3.org/2000/svg"
                    aria-hidden="true"
                  >
                    <rect
                      x="6"
                      y="6"
                      width="12"
                      height="12"
                      rx="2"
                      fill="currentColor"
                    />
                  </svg>
                </button>
                <span v-if="msg.meta">{{ msg.meta }}</span>
              </div>
            </div>
          </template>
        </template>
      </div>

      <div class="chat-input-area">
        <div
          v-if="recState === 'recording'"
          class="chat-voice-status rec"
        >
          <span
            class="rec-dot"
            aria-hidden="true"
          />
          <span>Recording {{ recClock }}</span>
          <button
            class="voice-cancel"
            type="button"
            @click="stopRecording(true)"
          >
            Cancel
          </button>
        </div>
        <div
          v-else-if="recState === 'transcribing'"
          class="chat-voice-status"
        >
          <span
            class="mic-spinner"
            aria-hidden="true"
          />
          <span>Transcribing…</span>
          <button
            class="voice-cancel"
            type="button"
            @click="cancelVoiceInput"
          >
            Cancel
          </button>
        </div>
        <div class="chat-input-floating">
          <textarea
            ref="inputEl"
            v-model="input"
            class="chat-textarea"
            :disabled="disabled"
            aria-label="Message Axon"
            placeholder="Message Axon…"
            rows="1"
            @keydown="onKeydown"
          />
          <button
            v-if="wakeSupported"
            class="btn-mic btn-wake"
            :disabled="recState !== 'idle'"
            :class="{ 'is-listening': wakeState === 'listening' }"
            type="button"
            :title="wakeState === 'starting' ? 'Starting wake word (click to cancel)' : wakeEnabled ? 'Wake word is on — say “Hey Axon” (click to turn off)' : 'Turn on the “Hey Axon” wake word'"
            @click="toggleWake"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              xmlns="http://www.w3.org/2000/svg"
              aria-hidden="true"
            >
              <path
                d="M4 10v4"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
              <path
                d="M8 7v10"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
              <path
                d="M12 4v16"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
              <path
                d="M16 7v10"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
              <path
                d="M20 10v4"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
            </svg>
          </button>
          <button
            v-if="wakeSupported"
            class="btn-mic btn-wake-tune"
            type="button"
            title="Follow-up window tuning"
            @click="tuningOpen = true"
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
              <circle cx="12" cy="12" r="3" stroke="currentColor" stroke-width="2" />
              <path
                d="M12 2v3M12 19v3M2 12h3M19 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M18.4 5.6l-2.1 2.1M7.7 16.3l-2.1 2.1"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
            </svg>
          </button>
          <button
            v-if="micSupported"
            class="btn-mic"
            :class="{ 'is-recording': recState === 'recording' }"
            type="button"
            :disabled="disabled || recState === 'transcribing' || recState === 'starting' || wakeState === 'starting'"
            :title="recState === 'recording' ? 'Stop and transcribe (Esc to cancel)' : 'Dictate a message'"
            @click="recState === 'recording' ? stopRecording() : startRecording()"
          >
            <span
              v-if="recState === 'transcribing'"
              class="mic-spinner"
              aria-hidden="true"
            />
            <svg
              v-else
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              xmlns="http://www.w3.org/2000/svg"
              aria-hidden="true"
            >
              <rect
                x="9"
                y="3"
                width="6"
                height="11"
                rx="3"
                stroke="currentColor"
                stroke-width="2"
              />
              <path
                d="M5 11a7 7 0 0 0 14 0"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
              <path
                d="M12 18v3"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
            </svg>
          </button>
          <button
            class="btn-chat-send"
            :class="{ 'is-stop': disabled }"
            :disabled="!disabled && !input.trim()"
            :title="disabled ? 'Stop (Esc)' : 'Send (Enter)'"
            @click="disabled ? stop() : send()"
          >
            <svg
              v-if="!disabled"
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              xmlns="http://www.w3.org/2000/svg"
            >
              <path
                d="M22 2L11 13"
                stroke="currentColor"
                stroke-width="2.5"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
              <path
                d="M22 2L15 22L11 13L2 9L22 2Z"
                fill="currentColor"
                opacity="0.4"
              />
              <path
                d="M22 2L15 22L11 13L2 9L22 2Z"
                stroke="currentColor"
                stroke-width="2.5"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <svg
              v-else
              width="16"
              height="16"
              viewBox="0 0 24 24"
              fill="none"
              xmlns="http://www.w3.org/2000/svg"
              aria-hidden="true"
            >
              <rect
                x="6"
                y="6"
                width="12"
                height="12"
                rx="2.5"
                fill="currentColor"
              />
            </svg>
          </button>
        </div>
        <div
          v-if="recState === 'idle'"
          class="chat-hints"
        >
          <span class="hint">Enter to send</span>
          <span class="hint">Shift+Enter for a new line</span>
          <span
            v-if="wakeState === 'listening'"
            class="hint"
          >Say “Hey Axon” to talk</span>
        </div>
      </div>
    </div>

    <!-- Follow-up window tuning (per-device, localStorage — see voiceTuning.js) -->
    <div
      v-if="tuningOpen"
      class="tune-backdrop"
      @click.self="tuningOpen = false"
    >
      <div
        class="tune-modal"
        role="dialog"
        aria-label="Follow-up window tuning"
      >
        <div class="tune-head">
          <h3>Follow-up window</h3>
          <button
            class="tune-close"
            title="Close"
            @click="tuningOpen = false"
          >✕</button>
        </div>
        <p class="tune-note">
          Saved on this device; applies to the next reply.
        </p>

        <label class="tune-row">
          <span class="tune-label">Follow-up window <em>{{ Math.round(voiceTuning.followupTicks / 10) }}s</em></span>
          <input
            type="range"
            :min="VOICE_TUNING_RANGES.followupTicks[0]"
            :max="VOICE_TUNING_RANGES.followupTicks[1]"
            step="10"
            v-model.number="voiceTuning.followupTicks"
            @change="applyVoiceTuning"
          />
          <span class="tune-hint">How long the mic stays open after a reply before it stops listening</span>
        </label>

        <label class="tune-row">
          <span class="tune-label">Barge-in <em>{{ voiceTuning.bargeEnabled === 1 ? 'on' : 'off' }}</em></span>
          <input
            type="checkbox"
            :checked="voiceTuning.bargeEnabled === 1"
            @change="voiceTuning.bargeEnabled = $event.target.checked ? 1 : 0; applyVoiceTuning()"
          />
          <span class="tune-hint">Talk over a reply to interrupt it. Best with headphones; relies on the browser's echo cancellation on speakers</span>
        </label>

        <label
          v-if="voiceTuning.bargeEnabled === 1"
          class="tune-row"
        >
          <span class="tune-label">Interrupt loudness <em>{{ (voiceTuning.bargeOnsetLevel / 1000).toFixed(3) }}</em></span>
          <input
            type="range"
            :min="VOICE_TUNING_RANGES.bargeOnsetLevel[0]"
            :max="VOICE_TUNING_RANGES.bargeOnsetLevel[1]"
            step="5"
            v-model.number="voiceTuning.bargeOnsetLevel"
            @change="applyVoiceTuning"
          />
          <span class="tune-hint">How loud you must speak to interrupt — raise it until distant or quiet voices no longer cut the reply off</span>
        </label>

        <div class="tune-actions">
          <button
            class="tune-reset"
            @click="resetVoiceTuning"
          >Reset to defaults</button>
          <button
            class="tune-done"
            @click="tuningOpen = false"
          >Done</button>
        </div>
      </div>
    </div>

    <EnrollWakeWord
      v-model="showEnrollWake"
      @enrolled="onWakeEnrolled"
    />
  </div>
</template>

<style scoped>
.trace-toggle {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 0;
  border: none;
  background: transparent;
  color: inherit;
  font: inherit;
  font-size: 12px;
  opacity: 0.75;
  cursor: pointer;
}

.trace-toggle:hover {
  opacity: 1;
}

.trace-chevron {
  display: inline-block;
  transition: transform 0.15s var(--ease-out);
}

.trace-chevron.open {
  transform: rotate(90deg);
}

.trace-items {
  margin-top: 6px;
}

.chat-workspace {
  display: flex;
  flex-direction: row;
  height: 100%;
  width: 100%;
  min-height: 0;
}

.chat-workspace > .chat-layout {
  flex: 1;
  min-width: 0;
}

.conv-pane {
  width: clamp(216px, 19vw, 296px);
  order: 1;
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 20px 14px;
  border-left: 1px solid var(--border);
  background: var(--surface);
  min-height: 0;
}

.conv-new {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 10px 12px;
  border-radius: 10px;
  border: 1px solid var(--accent);
  background: var(--accent);
  color: var(--bg-card);
  font-size: 0.9rem;
  font-weight: 600;
  cursor: pointer;
  transition: background 0.15s var(--ease-out), border-color 0.15s var(--ease-out);
}

.conv-new:hover {
  background: color-mix(in srgb, var(--accent) 84%, black);
}

.conv-search {
  margin-bottom: 8px;
}

.conv-list {
  flex: 1;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-height: 0;
}

.conv-empty {
  font-size: 0.82rem;
  color: var(--muted);
  padding: 16px 8px;
  line-height: 1.6;
}

.conv-item {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 12px;
  border-radius: 9px;
  cursor: pointer;
  transition: background 0.12s var(--ease-out);
}

.conv-item:hover {
  background: rgba(148, 163, 184, 0.1);
}

.conv-item.active {
  background: var(--accentDim);
}

.conv-item-text {
  width: 100%;
  text-align: left;
  font: inherit;
  color: inherit;
  background: none;
  border: 0;
  cursor: pointer;
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.conv-title {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  font-size: 0.88rem;
}

.conv-snippet {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  font-size: 0.76rem;
  opacity: 0.65;
}

.conv-snippet mark {
  background: rgba(94, 234, 212, 0.35);
  color: inherit;
  border-radius: 2px;
  padding: 0 1px;
}

.conv-rename {
  flex: 1;
  min-width: 0;
  font-size: 0.88rem;
  font-family: inherit;
  color: var(--text);
  background: var(--bg-card);
  border: 1px solid rgba(94, 234, 212, 0.5);
  border-radius: 6px;
  padding: 3px 6px;
  outline: none;
}

.conv-del,
.conv-edit {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 4px;
  border: none;
  background: transparent;
  color: inherit;
  opacity: 0;
  border-radius: 6px;
  cursor: pointer;
  transition: opacity 0.12s var(--ease-out), background 0.12s var(--ease-out), color 0.12s var(--ease-out);
}

.conv-item:focus-within .conv-del,
.conv-item:focus-within .conv-edit,
.conv-item:hover .conv-del,
.conv-item.active .conv-del,
.conv-item:hover .conv-edit,
.conv-item.active .conv-edit {
  opacity: 0.6;
}

.conv-del:hover {
  opacity: 1 !important;
  background: rgba(239, 68, 68, 0.15);
  color: #f87171;
}

.conv-edit:hover {
  opacity: 1 !important;
  background: color-mix(in srgb, var(--accent) 15%, transparent);
  color: var(--accent);
}

/* Rehydrated messages skip the entrance animation (flag set in rowToMessage). */
.chat-msg.no-anim {
  animation: none;
}

/* ── Voice status strip ─────────────────────────────────────────────────── */
/* Sits above the composer on every screen size. It replaced the hint-row
   text so recording / transcribing feedback survives on
   phones (where .chat-hints is hidden), and its Cancel button is the touch
   equivalent of Esc. */
.chat-voice-status {
  display: flex;
  align-items: center;
  gap: 8px;
  max-width: 100%;
  min-height: 32px;
  margin-bottom: 8px;
  padding: 4px 6px 4px 14px;
  border: 1px solid var(--border);
  border-radius: 999px;
  background: var(--bg-card);
  font-size: 0.8rem;
  color: var(--muted);
}

.chat-voice-status.rec {
  color: var(--red);
  border-color: color-mix(in srgb, var(--red) 45%, transparent);
}

.chat-voice-status .rec-dot {
  margin-right: 0;
}

.voice-heard {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.voice-cancel {
  flex-shrink: 0;
  margin-left: 4px;
  min-height: 26px;
  padding: 0 12px;
  border: 1px solid var(--border);
  border-radius: 999px;
  background: transparent;
  color: var(--text);
  font: inherit;
  font-size: 0.76rem;
  font-weight: 600;
  cursor: pointer;
  transition: background 0.12s var(--ease-out);
}

.voice-cancel:hover {
  background: color-mix(in srgb, var(--text) 8%, transparent);
}

/* ── Voice input ────────────────────────────────────────────────────────── */
.btn-mic {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 40px;
  height: 40px;
  margin-left: 8px;
  padding: 0;
  flex-shrink: 0;
  border: 1px solid color-mix(in srgb, var(--text) 18%, transparent);
  border-radius: var(--r-md);
  background: transparent;
  color: inherit;
  cursor: pointer;
  transition: color 0.15s var(--ease-out), border-color 0.15s var(--ease-out), background 0.15s var(--ease-out);
}

.btn-mic:not(:disabled):hover {
  color: var(--accent);
  border-color: color-mix(in srgb, var(--accent) 45%, transparent);
}

.btn-mic:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

.btn-mic.is-recording {
  color: var(--red);
  background: var(--redDim);
  border-color: color-mix(in srgb, var(--red) 55%, transparent);
  animation: mic-pulse 1.6s ease-in-out infinite;
}

@keyframes mic-pulse {
  0%,
  100% {
    box-shadow: 0 0 0 0 color-mix(in srgb, var(--red) 35%, transparent);
  }
  50% {
    box-shadow: 0 0 0 6px transparent;
  }
}

.mic-spinner {
  width: 16px;
  height: 16px;
  border: 2px solid color-mix(in srgb, var(--text) 25%, transparent);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: mic-spin 0.8s linear infinite;
}

@keyframes mic-spin {
  to {
    transform: rotate(360deg);
  }
}

.rec-hint {
  display: inline-flex;
  align-items: center;
  color: var(--red);
}

.rec-dot {
  display: inline-block;
  width: 8px;
  height: 8px;
  margin-right: 6px;
  border-radius: 50%;
  background: var(--red);
  animation: rec-blink 1s ease-in-out infinite;
}

@keyframes rec-blink {
  50% {
    opacity: 0.3;
  }
}

/* ── Wake word ──────────────────────────────────────────────────────────── */
/* Passive listening tints the toggle; while a wake-triggered capture runs,
   the shared mic-button recording styles carry the "mic is hot" look. */
.btn-wake.is-listening {
  color: var(--accent);
  border-color: color-mix(in srgb, var(--accent) 45%, transparent);
}

/* ── Hands-free overlay ─────────────────────────────────────────────────── */
/* Covers the log + composer with the animated orb (VoiceOrb.vue) for the
   duration of an active "Hey Axon" exchange — see handsFreeActive in the
   script. .chat-layout carries position: relative for this (style.css). */
.handsfree-overlay {
  position: absolute;
  inset: 0;
  z-index: 20;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 20px;
  background: color-mix(in srgb, var(--bg) 92%, transparent);
  backdrop-filter: blur(6px);
}

.handsfree-close {
  position: absolute;
  top: 16px;
  right: 16px;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 36px;
  height: 36px;
  border: 1px solid color-mix(in srgb, var(--text) 18%, transparent);
  border-radius: var(--r-md);
  background: transparent;
  color: var(--text);
  cursor: pointer;
  transition: color 0.15s var(--ease-out), border-color 0.15s var(--ease-out);
}

.handsfree-close:hover {
  color: var(--accent);
  border-color: color-mix(in srgb, var(--accent) 45%, transparent);
}

.handsfree-status {
  font-family: var(--font-mono);
  font-size: 0.85rem;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: color-mix(in srgb, var(--text) 72%, transparent);
}

/* The orb is the pause/resume target; the scrim around it closes. */
.handsfree-orb-tap {
  cursor: pointer;
}

/* ── Read aloud ─────────────────────────────────────────────────────────── */
.msg-speak {
  display: inline-flex;
  align-items: center;
  padding: 2px;
  margin-right: 6px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: inherit;
  opacity: 0;
  cursor: pointer;
  vertical-align: middle;
  transition: opacity 0.12s var(--ease-out), color 0.12s var(--ease-out);
}

.chat-msg.agent:focus-within .msg-speak,
.chat-msg.agent:hover .msg-speak,
.msg-speak.speaking {
  opacity: 0.65;
}

.msg-speak:hover {
  opacity: 1;
  color: var(--accent);
}

@media (min-width: 1080px) {
  .conv-pane .conv-drawer-head {
    display: block;
    font: 600 1.125rem var(--font-display);
    margin: 6px 0 12px;
  }

  .conv-drawer-close {
    display: none;
  }
}

/* ── Phone layer (shares the shell's 768px breakpoint) ──────────────────── */
/* Hidden outside the phone breakpoint. */
.chat-mobile-bar,
.conv-drawer-head,
.conv-overlay {
  display: none;
}

@media (max-width: 1079px) {
  /* Slim header inside the chat column: History opens the drawer, plus a
     reachable New chat (the drawer's own button is off-canvas). */
  .chat-mobile-bar {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    background: var(--header-bg);
  }

  .chat-mobile-btn {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    min-height: 38px;
    padding: 0 13px;
    border: 1px solid var(--border);
    border-radius: 999px;
    background: var(--bg-card);
    color: var(--text);
    font: inherit;
    font-size: 0.82rem;
    font-weight: 600;
    cursor: pointer;
  }

  .chat-mobile-btn:active {
    background: color-mix(in srgb, var(--text) 8%, transparent);
  }

  .chat-mobile-new {
    margin-left: auto;
  }

  /* The history pane becomes an off-canvas drawer. Relies on the mobile
     layer disabling the page-enter animation (<768px): its fill-mode keeps a
     transform on .page.active that would otherwise become this fixed
     element's containing block. */
  .conv-pane {
    position: fixed;
    top: 0;
    bottom: 0;
    left: 0;
    width: min(320px, 86vw);
    z-index: 960; /* above the tab bar (890), below the shell drawer (1000) */
    background: var(--surface);
    border-right: 1px solid var(--border);
    padding: calc(12px + env(safe-area-inset-top)) 10px calc(12px + env(safe-area-inset-bottom)) max(10px, env(safe-area-inset-left));
    transform: translateX(-100%);
    visibility: hidden;
    transition: transform 0.26s cubic-bezier(0.4, 0, 0.2, 1), visibility 0s linear 0.26s;
  }

  .conv-pane.open {
    transform: none;
    visibility: visible;
    transition: transform 0.26s cubic-bezier(0.4, 0, 0.2, 1);
  }

  .conv-overlay {
    display: block;
    position: fixed;
    inset: 0;
    z-index: 950;
    background: rgba(0, 0, 0, 0.55);
    backdrop-filter: blur(3px);
    -webkit-backdrop-filter: blur(3px);
  }

  .conv-drawer-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 0 0 6px;
    font-size: 0.9rem;
    font-weight: 700;
  }

  .conv-drawer-close {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 40px;
    height: 40px;
    border: none;
    border-radius: var(--r-md);
    background: transparent;
    color: inherit;
    cursor: pointer;
  }

  .conv-drawer-close:active {
    background: color-mix(in srgb, var(--text) 8%, transparent);
  }

  /* Thumb-sized rows and composer buttons (44px minimum). */
  .conv-item {
    min-height: 44px;
  }

  .btn-mic {
    width: 44px;
    height: 44px;
    margin-left: 6px;
  }
}

/* Touch has no hover: the hover-revealed actions must stay visible, or
   delete / rename / read-aloud simply don't exist on phones. */
@media (hover: none) {
  .conv-item .conv-del,
  .conv-item .conv-edit {
    opacity: 0.45;
  }

  .chat-msg.agent .msg-speak {
    opacity: 0.55;
  }
}

@media (max-width: 600px) {
  .chat-input-floating {
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: 4px;
    padding: 6px;
  }

  .chat-input-floating .chat-textarea {
    flex: 1 0 100%;
    padding: 8px;
    max-height: 25dvh;
    overflow-y: auto;
  }

  .chat-input-floating button { margin-left: 0; }
}

/* ── Follow-up window tuning modal ─────────────────────────────────────────── */
.btn-wake-tune {
  opacity: 0.7;
}
.btn-wake-tune:hover {
  opacity: 1;
}
.tune-backdrop {
  position: fixed;
  inset: 0;
  z-index: 100;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  background: rgba(0, 0, 0, 0.5);
}
.tune-modal {
  width: 100%;
  max-width: 420px;
  max-height: 90vh;
  overflow-y: auto;
  background: var(--bg-card);
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  padding: 20px;
  box-shadow: 0 12px 40px rgba(0, 0, 0, 0.4);
}
.tune-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 4px;
}
.tune-head h3 {
  margin: 0;
  font-size: 16px;
  color: var(--accent);
}
.tune-close {
  border: none;
  background: transparent;
  color: var(--muted);
  font-size: 16px;
  cursor: pointer;
  padding: 4px 8px;
}
.tune-close:hover {
  color: var(--text);
}
.tune-note {
  margin: 0 0 12px;
  font-size: 12px;
  color: var(--muted);
}
.tune-row {
  display: block;
  margin-top: 16px;
}
.tune-label {
  display: flex;
  justify-content: space-between;
  font-size: 13px;
  color: var(--text);
  margin-bottom: 6px;
}
.tune-label em {
  font-style: normal;
  color: var(--accent);
  font-variant-numeric: tabular-nums;
}
.tune-row input[type='range'] {
  width: 100%;
  accent-color: var(--accent);
}
.tune-hint {
  display: block;
  margin-top: 4px;
  font-size: 11px;
  color: var(--muted);
}
.tune-actions {
  display: flex;
  justify-content: space-between;
  gap: 12px;
  margin-top: 22px;
}
.tune-reset,
.tune-done {
  border-radius: var(--r-md);
  padding: 8px 16px;
  font-size: 13px;
  cursor: pointer;
}
.tune-reset {
  border: 1px solid var(--border);
  background: transparent;
  color: var(--muted);
}
.tune-reset:hover {
  color: var(--text);
}
.tune-done {
  border: none;
  background: var(--accent);
  color: var(--bg);
  font-weight: 600;
}
</style>
