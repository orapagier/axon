<script setup>
import { ref, computed, onMounted, watch } from 'vue'
import { get, post, put, del } from '../lib/api.js'
import { toast } from '../lib/toast.js'
import { confirmDialog } from '../lib/confirm.js'
import { fmtTokens, timeAgo } from '../lib/utils.js'
import Modal from '../components/Modal.vue'
import SearchableSelect from '../components/SearchableSelect.vue'
import { useHeaderSearch } from '../lib/headerSearch.js'

const models = ref([])
const modelSearch = ref('')
const statusFilter = ref('all')

useHeaderSearch('models', {
  query: modelSearch,
  placeholder: 'Search models by name or role…',
  visible: computed(() => models.value.length > 0),
})
const filteredModels = computed(() => {
  const q = modelSearch.value.trim().toLowerCase()
  return models.value.filter(m => {
    if (statusFilter.value === 'enabled' && m.enabled === false) return false
    if (statusFilter.value === 'disabled' && m.enabled !== false) return false
    if (statusFilter.value === 'errors' && !hasModelError(m)) return false
    return !q || m.name.toLowerCase().includes(q) || (m.role || '').toLowerCase().includes(q)
  })
})

function hasModelError(m) {
  return m.consecutive_errors > 0 || m.status === 'unavailable' ||
    (m.enabled === false && m.disabled_reason && m.disabled_reason !== 'manual')
}
const modalOpen = ref(false)
const editing = ref(false)
const form = ref({
  name: '',
  provider: 'openai',
  model_id: '',
  api_key: '',
  base_url: '',
  priority: 1,
  role: '',
  voice: '',
  max_tokens: 4096,
})

const PROVIDERS = [
  { value: 'openai', label: 'OpenAI' },
  { value: 'google', label: 'Google Gemini' },
  { value: 'anthropic', label: 'Anthropic' },
  { value: 'groq', label: 'Groq' },
  { value: 'cerebras', label: 'Cerebras' },
  { value: 'mistral', label: 'Mistral AI' },
  { value: 'nvidia', label: 'NVIDIA' },
  { value: 'openrouter', label: 'OpenRouter' },
  { value: 'cloudflare', label: 'Cloudflare Workers AI' },
  { value: 'ollama', label: 'Ollama' },
  { value: 'elevenlabs', label: 'ElevenLabs (speech)' },
  { value: 'deepgram', label: 'Deepgram (speech — STT + TTS)' },
  // Any host not listed: the backend treats unknown providers as
  // OpenAI-compatible everywhere (chat calls, model listing, audio endpoints
  // key off base_url), so a custom host only needs this entry, a Base URL,
  // and an API key.
  { value: 'custom', label: 'Custom (OpenAI-compatible — set Base URL)' },
]

// Live Model-ID dropdown: options are the provider's models, prefetched daily
// server-side into a cache and read (never a live provider call) via this
// endpoint. Free text always overrides — this only offers suggestions.
const availableModels = ref([])
const modelsLoading = ref(false)

// Shape the prefetched models for SearchableSelect: a compact, searchable,
// in-place dropdown that closes on pick and lets any ID be typed as an override.
const modelIdOptions = computed(() =>
  availableModels.value.map((o) => ({
    value: o.id,
    name: o.id,
    description: o.label && o.label !== o.id ? o.label : '',
  }))
)
// Live Voice dropdown, same shape as the Model-ID one above. Separate because a
// speech provider splits the *engine* (model_id) from the *speaker* (voice):
// on ElevenLabs the voice is an opaque id in the request path
// ("21m00Tcm4TlvDq8ikWAM"), so without this the field means copying UUIDs out
// of their dashboard. `label` carries the name a human can actually pick by.
const availableVoices = ref([])
const voicesLoading = ref(false)

// Voices only exist for speech providers; every other provider hides the field.
const isSpeechProvider = computed(() => form.value.provider === 'elevenlabs')

const voiceOptions = computed(() =>
  availableVoices.value.map((o) => ({
    value: o.id,
    name: o.label || o.id,
    description: o.label && o.label !== o.id ? o.id : '',
  }))
)

let modelsFetchSeq = 0
let modelsFetchTimer = null
let voicesFetchSeq = 0
let voicesFetchTimer = null

async function fetchAvailableVoices() {
  if (!isSpeechProvider.value) {
    availableVoices.value = []
    return
  }
  const seq = ++voicesFetchSeq
  voicesLoading.value = true
  try {
    const r = await post('/models/voices', {
      provider: form.value.provider,
      base_url: form.value.base_url || '',
      // The key typed into the still-unsaved form: the dropdown has to work
      // before the model row exists. Blank falls back server-side to a key
      // already configured for this provider.
      api_key: form.value.api_key || '',
    })
    if (seq !== voicesFetchSeq) return
    availableVoices.value = r && r.ok && Array.isArray(r.voices) ? r.voices : []
  } catch {
    if (seq === voicesFetchSeq) availableVoices.value = []
  } finally {
    if (seq === voicesFetchSeq) voicesLoading.value = false
  }
}

function scheduleFetchVoices() {
  clearTimeout(voicesFetchTimer)
  voicesFetchTimer = setTimeout(fetchAvailableVoices, 400)
}

async function fetchAvailableModels() {
  const provider = form.value.provider
  if (!provider) {
    availableModels.value = []
    return
  }
  const seq = ++modelsFetchSeq
  modelsLoading.value = true
  try {
    const r = await post('/models/available', {
      provider,
      base_url: form.value.base_url || '',
      // A first-time provider has no saved key, so the form's key is what
      // makes the live list work.
      api_key: form.value.api_key || '',
      // On edit, let the backend reuse the model's own base_url grouping.
      name: editing.value ? form.value.name : undefined,
    })
    if (seq !== modelsFetchSeq) return // superseded by a newer request
    availableModels.value = r && r.ok && Array.isArray(r.models) ? r.models : []
  } catch {
    if (seq === modelsFetchSeq) availableModels.value = []
  } finally {
    if (seq === modelsFetchSeq) modelsLoading.value = false
  }
}

function scheduleFetchModels() {
  clearTimeout(modelsFetchTimer)
  modelsFetchTimer = setTimeout(fetchAvailableModels, 400)
}

// Refetch when the provider, base URL or key changes while the modal is open —
// the form's key is what authorizes the live list for a first-time provider.
watch(
  () => [form.value.provider, form.value.base_url, form.value.api_key],
  () => {
    if (modalOpen.value) scheduleFetchModels()
  }
)

// The voice list additionally depends on the key typed into the form, since a
// fresh ElevenLabs account has its own cloned voices.
watch(
  () => [form.value.provider, form.value.base_url, form.value.api_key],
  () => {
    if (modalOpen.value) scheduleFetchVoices()
  }
)

// Picking the speech provider is a strong signal about the role; pre-select it
// so the model actually lands in the TTS pool instead of the chat one.
watch(
  () => form.value.provider,
  (p) => {
    if (p === 'elevenlabs' && !form.value.role) form.value.role = 'tts'
  }
)

async function load() {
  const d = await get('/models')
  models.value = d.models || []
}

// A stored voice is an opaque id ("21m00Tcm4TlvDq8ikWAM"), which tells a reader
// nothing on the row. Swap in the human name when the cached voice list has
// been loaded for this session; fall back to the id otherwise.
function voiceLabel(id) {
  const hit = availableVoices.value.find((v) => v.id === id)
  return hit && hit.label ? hit.label : id
}

function showAdd() {
  editing.value = false
  form.value = {
    name: '',
    provider: 'openai',
    model_id: '',
    api_key: '',
    base_url: '',
    priority: 1,
    role: '',
    voice: '',
    max_tokens: 4096,
  }
  availableModels.value = []
  availableVoices.value = []
  modalOpen.value = true
  fetchAvailableModels()
  fetchAvailableVoices()
}

function showEdit(m) {
  editing.value = true
  form.value = {
    name: m.name,
    provider: m.provider,
    model_id: m.model_id,
    api_key: '',
    base_url: m.base_url || '',
    priority: m.priority,
    role: m.role || '',
    voice: m.voice || '',
    max_tokens: m.max_tokens || 4096,
  }
  availableModels.value = []
  availableVoices.value = []
  modalOpen.value = true
  fetchAvailableModels()
  fetchAvailableVoices()
}

async function save() {
  if (!form.value.name || (!editing.value && !form.value.api_key)) {
    return toast('Name and API key are required for new models', false)
  }
  const r = editing.value
    ? await put(`/models/${encodeURIComponent(form.value.name)}`, form.value)
    : await post('/models', form.value)
  toast(r.ok ? 'Model saved' : r.error, r.ok)
  if (r.ok) {
    modalOpen.value = false
    load()
  }
}

async function toggle(m) {
  const r = await put(`/models/${encodeURIComponent(m.name)}`, {
    enabled: m.enabled === false,
  })
  toast(r.ok ? 'Updated' : r.error, r.ok)
  load()
}

async function enableAll() {
  const names = models.value.filter(m => m.enabled === false).map(m => m.name)
  if (names.length === 0) return
  const r = await put('/models/bulk', { names, enabled: true })
  toast(r.ok ? 'Enabled all models' : r.error, r.ok)
  load()
}

async function disableAll() {
  const names = models.value.filter(m => m.enabled !== false).map(m => m.name)
  if (names.length === 0) return
  const r = await put('/models/bulk', { names, enabled: false })
  toast(r.ok ? 'Disabled all models' : r.error, r.ok)
  load()
}

async function remove(m) {
  const ok = await confirmDialog(`"${m.name}" will be permanently removed.`, {
    title: 'Delete Model',
    confirmText: 'Delete',
  })
  if (!ok) return
  const r = await del(`/models/${encodeURIComponent(m.name)}`)
  toast(r.ok ? 'Deleted' : r.error, r.ok)
  load()
}

async function reset(m) {
  const r = await post(`/models/${encodeURIComponent(m.name)}/reset`, {})
  toast(r.ok ? `${m.name} reset` : r.error, r.ok)
  load()
}

// One visual state per row: disabled overrides live status.
function stateKey(m) {
  if (m.enabled === false) return 'off'
  if (m.status === 'available') return 'ok'
  if (m.status === 'rate_limited') return 'warn'
  return 'err'
}

const STATE_LABEL = { ok: 'available', warn: 'rate limited', err: 'unavailable', off: 'disabled' }

// Homeostasis auto-disable categories (see homeostasis.rs DISABLEABLE_CATEGORIES)
// plus the dashboard's own 'manual' reason, mapped to a plain-language label.
const DISABLED_REASON_LABEL = {
  manual: 'Disabled manually',
  payment_required: 'Auto-disabled: payment required',
  server_error: 'Auto-disabled: provider server error',
  timeout: 'Auto-disabled: timed out',
  unreachable: 'Auto-disabled: provider unreachable',
}

function disabledReasonLabel(m) {
  if (m.enabled !== false) return ''
  if (m.disabled_reason && DISABLED_REASON_LABEL[m.disabled_reason]) {
    return DISABLED_REASON_LABEL[m.disabled_reason]
  }
  if (m.disabled_reason) return `Auto-disabled: ${m.disabled_reason}`
  return 'Disabled (reason unknown)'
}

const summary = computed(() => {
  const c = { total: models.value.length, healthy: 0, rateLimited: 0, unavailable: 0, disabled: 0 }
  for (const m of models.value) {
    if (m.enabled === false) {
      c.disabled++
    } else if (m.status === 'rate_limited') {
      c.rateLimited++
    } else if (m.status === 'available') {
      c.healthy++
    } else {
      c.unavailable++
    }
  }
  return c
})

function getPct(m) {
  const rl = m.rl_snapshot || {}
  if (rl.tokens_remaining_per_min && rl.tokens_limit_per_min) {
    return Math.round((rl.tokens_remaining_per_min / rl.tokens_limit_per_min) * 100)
  }
  return null
}

onMounted(load)
</script>

<template>
  <div class="page-wrap models-page">
    <div class="page-toolbar">
      <p class="page-readout">
        <span class="readout-em">{{ summary.total }}</span> {{ summary.total === 1 ? 'model' : 'models' }}
        · <span class="readout-em">{{ summary.healthy }}</span> healthy
        <template v-if="summary.rateLimited">
          · {{ summary.rateLimited }} rate limited
        </template>
        <template v-if="summary.unavailable">
          · {{ summary.unavailable }} unavailable
        </template>
        <template v-if="summary.disabled">
          · {{ summary.disabled }} disabled
        </template>
      </p>
      <div class="toolbar-actions">
        <select
          v-if="models.length"
          v-model="statusFilter"
          class="model-status-filter"
          aria-label="Filter models by status"
        >
          <option value="all">
            All models
          </option>
          <option value="enabled">
            Enabled only
          </option>
          <option value="disabled">
            Disabled only
          </option>
          <option value="errors">
            With errors
          </option>
        </select>
        <button
          class="btn btn-ghost"
          :disabled="!models.length"
          @click="enableAll"
        >
          Enable all
        </button>
        <button
          class="btn btn-ghost"
          :disabled="!models.length"
          @click="disableAll"
        >
          Disable all
        </button>
        <button
          class="btn btn-ghost"
          @click="load"
        >
          Refresh
        </button>
        <button
          class="btn btn-save"
          @click="showAdd"
        >
          Add model
        </button>
      </div>
    </div>

    <div
      v-if="models.length === 0"
      class="empty-state"
    >
      <p class="empty-title">
        No models configured
      </p>
      <p class="empty-hint">
        Add a model to give the agent a brain to run on.
      </p>
    </div>

    <div
      v-else-if="filteredModels.length === 0"
      class="empty-state"
    >
      <p class="empty-title">
        No matching models
      </p>
      <p class="empty-hint">
        Try another status or search term.
      </p>
    </div>

    <section
      v-else
      class="panel"
    >
      <div class="panel-head">
        <h2 class="panel-title">
          Model fleet
        </h2>
        <span class="panel-count">{{ filteredModels.length }} shown</span>
      </div>

      <div class="row-list">
        <div
          v-for="m in filteredModels"
          :key="m.name"
          class="list-row model-row"
          :class="{ off: m.enabled === false }"
        >
          <div class="row-line">
            <div class="model-ident">
              <span
                class="state-dot"
                :class="stateKey(m)"
                :title="STATE_LABEL[stateKey(m)]"
              />
              <span class="row-title">{{ m.name }}</span>
              <span
                v-if="m.role"
                class="mono-chip"
              >{{ m.role }}</span>
              <span
                v-if="m.voice"
                class="mono-chip"
                title="Voice this speech model speaks with"
              >🔊 {{ voiceLabel(m.voice) }}</span>
              <span
                class="model-state-label"
                :class="stateKey(m)"
              >{{ STATE_LABEL[stateKey(m)] }}</span>
              <span
                v-if="m.enabled === false"
                class="mono-chip disabled-reason-chip"
                :class="{ 'is-manual': m.disabled_reason === 'manual' }"
              >{{ disabledReasonLabel(m) }}</span>
            </div>
            <div class="model-actions">
              <button
                class="btn btn-xs btn-ghost row-action"
                @click="showEdit(m)"
              >
                Edit
              </button>
              <button
                v-if="m.consecutive_errors > 0 || (m.status && m.status !== 'available')"
                class="btn btn-xs btn-ghost row-action"
                @click="reset(m)"
              >
                Reset
              </button>
              <button
                class="btn btn-xs btn-danger row-action"
                @click="remove(m)"
              >
                Delete
              </button>
              <button
                class="switch"
                type="button"
                role="switch"
                :aria-checked="m.enabled === false ? 'false' : 'true'"
                :aria-label="`${m.enabled === false ? 'Enable' : 'Disable'} ${m.name}`"
                :title="m.enabled === false ? 'Enable' : 'Disable'"
                @click="toggle(m)"
              />
            </div>
          </div>

          <div class="model-meta">
            <span class="mono-chip">{{ m.provider }}</span>
            <span class="mono-chip">P{{ m.priority }}</span>
            <span class="model-id">{{ m.model_id }}</span>
            <span class="model-readout">
              {{ m.total_calls }} calls
              · {{ fmtTokens(m.total_input_tokens) }} in / {{ fmtTokens(m.total_output_tokens) }} out
              · <span :class="{ 'readout-err': m.consecutive_errors > 0 }">{{ m.consecutive_errors }} errors</span>
              <template v-if="m.rate_limit_reset_at">
                · resets {{ timeAgo(m.rate_limit_reset_at) }}
              </template>
            </span>
          </div>

          <div
            v-if="getPct(m) !== null"
            class="rate-row"
            :title="`${m.rl_snapshot.tokens_remaining_per_min} / ${m.rl_snapshot.tokens_limit_per_min} tokens remaining`"
          >
            <div class="rate-track">
              <div
                class="rate-fill"
                :style="{ width: getPct(m) + '%' }"
              />
            </div>
            <span class="rate-pct">{{ getPct(m) }}% left</span>
          </div>
        </div>
      </div>
    </section>
  </div>

  <Modal
    v-model="modalOpen"
    :title="editing ? `Edit Model: ${form.name}` : 'Add AI Model'"
    :max-width="'720px'"
  >
    <div class="model-form">
      <div class="form-grid">
        <div class="form-field">
          <label>Internal name</label>
          <input
            v-model="form.name"
            type="text"
            :disabled="editing"
            placeholder="e.g. gpt-4-prod"
          >
        </div>
        <div class="form-field">
          <label>Provider</label>
          <select v-model="form.provider">
            <option
              v-for="p in PROVIDERS"
              :key="p.value"
              :value="p.value"
            >
              {{ p.label }}
            </option>
          </select>
        </div>
      </div>

      <div class="form-field">
        <label>
          Model ID
          <span
            v-if="modelsLoading"
            class="field-note"
          >loading…</span>
          <span
            v-else-if="availableModels.length"
            class="field-note"
          >{{ availableModels.length }} available</span>
        </label>
        <SearchableSelect
          v-model="form.model_id"
          :options="modelIdOptions"
          :allow-custom-value="true"
          placeholder="e.g. gpt-4o"
        />
        <p class="field-hint">
          Pick from the provider's available models, or type any ID to override.
        </p>
      </div>

      <div class="form-field">
        <label>API key</label>
        <input
          v-model="form.api_key"
          type="password"
          placeholder="••••••••••••••••"
        >
      </div>

      <div class="form-field">
        <label>Base URL {{ form.provider === 'custom' ? '(required)' : '(optional)' }}</label>
        <input
          v-model="form.base_url"
          type="text"
          placeholder="https://api.openai.com/v1"
        >
        <p
          v-if="form.provider === 'custom'"
          class="field-hint"
        >
          Required for a custom provider — the OpenAI-compatible root, e.g. https://api.deepinfra.com/v1. Model listing, chat, STT and TTS all use it.
        </p>
      </div>

      <div
        v-if="isSpeechProvider"
        class="form-field"
      >
        <label>
          Voice
          <span
            v-if="voicesLoading"
            class="field-note"
          >loading…</span>
          <span
            v-else-if="availableVoices.length"
            class="field-note"
          >{{ availableVoices.length }} available</span>
        </label>
        <SearchableSelect
          v-model="form.voice"
          :options="voiceOptions"
          :allow-custom-value="true"
          placeholder="e.g. Rachel"
        />
        <p class="field-hint">
          Who speaks. Required by ElevenLabs — the voice is part of the request
          URL, so there is no provider default. Leave blank to use the global
          <code>tts.voice</code> from Settings → Voice Replies.
        </p>
      </div>

      <div class="form-grid">
        <div class="form-field">
          <label>Priority</label>
          <input
            v-model="form.priority"
            type="number"
          >
        </div>
        <div class="form-field">
          <label>Role</label>
          <select v-model="form.role">
            <option value="">
              General
            </option>
            <optgroup label="Specialists">
              <option value="router">
                Router (cron / tool select)
              </option>
              <option value="tool_writer">
                Tool Writer
              </option>
              <option value="quality_checker">
                Quality Checker
              </option>
              <option value="memory_compressor">
                Memory Compressor
              </option>
              <option value="watcher">
                Watcher
              </option>
              <option value="image_model">
                Image Model (vision / generation)
              </option>
              <option value="tts">
                TTS (spoken replies)
              </option>
              <option value="stt">
                STT (voice transcription)
              </option>
            </optgroup>
            <option value="paid_model">
              Paid Fallback
            </option>
          </select>
        </div>
      </div>

      <div class="form-field">
        <label>Max tokens</label>
        <input
          v-model="form.max_tokens"
          type="number"
        >
      </div>
    </div>

    <div class="modal-actions">
      <button
        class="btn btn-ghost"
        @click="modalOpen = false"
      >
        Cancel
      </button>
      <button
        class="btn btn-save"
        @click="save"
      >
        Save model
      </button>
    </div>
  </Modal>
</template>

<style scoped>
.models-page {
  height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.toolbar-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.model-status-filter {
  width: auto;
  height: var(--btn-h);
  margin: 0;
  padding-block: 0;
}

.page-toolbar {
  flex-shrink: 0;
}

.models-page > .panel {
  display: flex;
  flex-direction: column;
  min-height: 0;
  flex: 1;
}

.models-page > .panel .panel-head {
  flex-shrink: 0;
}

.models-page > .panel .row-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

/* ── Row identity ─────────────────────────────────────────────────────────── */
.model-ident {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
  flex-wrap: wrap;
}

.state-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex-shrink: 0;
}

.state-dot.ok { background: var(--green); }
.state-dot.warn { background: var(--yellow); }
.state-dot.err { background: var(--red); }
.state-dot.off { background: var(--muted); opacity: 0.5; }

.model-state-label {
  font-family: var(--font-mono);
  font-size: 0.62rem;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--muted);
}

.model-state-label.warn { color: var(--yellow); }
.model-state-label.err { color: var(--red); }

/* Why a model is disabled: quiet by default (auto-disable), a touch warmer
   for a deliberate manual toggle so the two read as distinct causes. */
.disabled-reason-chip {
  color: var(--muted);
  border-color: color-mix(in srgb, var(--yellow) 35%, var(--border));
}

.disabled-reason-chip.is-manual {
  color: var(--text);
}

/* ── Row actions: quiet until the row is engaged ──────────────────────────── */
.model-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

/* ── Meta line ────────────────────────────────────────────────────────────── */
.model-meta {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px 8px;
  margin-top: 7px;
}

.model-id {
  font-family: var(--font-mono);
  font-size: 0.7rem;
  color: var(--muted);
  overflow-wrap: anywhere;
}

.model-readout {
  font-family: var(--font-mono);
  font-size: 0.66rem;
  color: var(--muted);
}

.readout-err {
  color: var(--red);
}

/* ── Rate-limit meter: hairline track, signal fill ────────────────────────── */
.rate-row {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-top: 8px;
}

.rate-track {
  flex: 0 1 180px;
  height: 3px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--text) 10%, transparent);
  overflow: hidden;
}

.rate-fill {
  height: 100%;
  border-radius: 999px;
  background: var(--accent);
  transition: width 0.4s var(--ease-out);
}

.rate-pct {
  font-family: var(--font-mono);
  font-size: 0.64rem;
  color: var(--muted);
  white-space: nowrap;
}

/* A disabled model fades back into the membrane. */
.model-row.off .row-title {
  color: var(--muted);
}

.model-row.off .model-meta,
.model-row.off .rate-row {
  opacity: 0.55;
}

/* ── Modal form ───────────────────────────────────────────────────────────── */
.model-form {
  display: flex;
  flex-direction: column;
  gap: 12px;
  max-height: calc(100vh - 250px);
  overflow-y: auto;
  padding-right: 4px;
}

.form-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 12px;
}

.form-field label {
  margin-top: 0;
}

.form-field input,
.form-field select {
  margin-bottom: 0;
}

/* Model-ID dropdown affordances: a count/loading note by the label and a quiet
   hint that manual entry always wins. */
.field-note {
  margin-left: 8px;
  font-family: var(--font-mono);
  font-size: 0.62rem;
  letter-spacing: 0.03em;
  text-transform: uppercase;
  color: var(--muted);
}

.field-hint {
  margin: 5px 0 0;
  font-size: 0.68rem;
  color: var(--muted);
}

.modal-actions {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
  margin-top: 18px;
  padding-top: 14px;
  border-top: 1px solid var(--border);
}

@media (max-width: 700px) {
  .form-grid {
    grid-template-columns: 1fr;
  }

  .model-actions {
    flex-wrap: wrap;
  }
}
</style>
