<script setup>
import { computed, onMounted, ref, watch } from 'vue'
import { get, post, put } from '../lib/api.js'
import { toast } from '../lib/toast.js'
import { useHeaderSearch } from '../lib/headerSearch.js'
import SearchableSelect from '../components/SearchableSelect.vue'
import SelfImprovementPanel from '../components/SelfImprovementPanel.vue'
import {
  localTtsConfig,
  localTtsEnabled,
  setLocalTtsEnabled,
  setLocalTtsUrl,
  setLocalTtsVoice,
  setLocalTtsSid,
  setLocalTtsSpeed,
  listLocalVoices,
  installLocalVoice,
  localNetworkPermission,
} from '../lib/ttsLocal.js'

const byCategory = ref({})
const settingsSearch = ref('')
const patternsText = ref('[\n]')
const patternsOriginal = ref('[\n]')
const testMsg = ref('')
const testResult = ref(null)
const activeSection = ref('')
const loaded = ref(false)
const retentionRunning = ref(false)
const retentionResult = ref('')

const CATEGORY_META = {
  agent: { title: 'Agent', description: 'Core agent-loop behavior: iteration and correction budgets, run/tool timeouts, tool scope, reasoning effort, temperature, token caps, and the system prompt.' },
  backup: { title: 'Backups', description: 'Daily local snapshots of axon.db and crm.db (VACUUM INTO), written to the Files page directory. Only the newest few are kept per database. These are on-instance only — copying them off the server is the operator’s responsibility.' },
  crm: { title: 'CRM', description: 'CRM behavior. Chat-agent write access (create/update/delete/convert/archive) is gated per-tool on the Tools page, not here — reads are always available to the agent.' },
  embedder: { title: 'Embeddings', description: 'OpenAI-compatible embeddings provider powering the semantic tool-routing tier and long-term memory recall.' },
  instagram: { title: 'Instagram Publishing', description: 'Media hosting URLs, bind address, TTL, and image/video processing waits.' },
  memory: { title: 'Memory', description: 'Retention, recall, and knowledge persistence behavior.' },
  messaging: { title: 'Messaging', description: 'Chat gateway tokens (Telegram, Discord, Slack) and Telegram workflow-runner access control.' },
  retention: { title: 'Database Retention', description: 'How long agent run history, tool observations, workflow runs, and webhook events are kept before the daily housekeeping sweep prunes them. Lower values keep the database smaller.' },
  router: { title: 'Router', description: 'Model failover behavior and the pattern → embedding → LLM tool-routing tiers.' },
  scheduler: { title: 'Scheduler', description: 'Background jobs, polling cadence, and automation timing.' },
  stt: { title: 'Voice Input', description: 'OpenAI-compatible speech-to-text powering the Chat page microphone and voice messages on the messaging gateways (Telegram voice notes, Slack audio clips). Nothing to configure here: add models tagged role=stt on the Models page and voice mode uses them automatically, failing over on rate limits and errors. This section is an optional override — a manual base URL + model (Groq: https://api.groq.com/openai/v1; OpenAI: https://api.openai.com/v1) used only when no role=stt model exists or the whole pool fails. Applies immediately, no restart needed.' },
  tts: { title: 'Voice Replies', description: 'Text-to-speech that speaks agent replies on the Chat page — after a voice message, the answer is read back in this voice. Ladder: the optional on-device engine on the machine you are browsing from (see tools/local-tts/install.sh — detected automatically) → local Piper on the server (free, offline) → models tagged role=tts on the Models page → this section (optional override) → the browser\'s built-in speech synthesis. Voice replies fall through whenever a rung is unavailable or fails. Applies immediately, no restart needed.' },
  watcher: { title: 'Smart Notifications', description: 'Auto-polling watchers (Gmail, Outlook, Calendar, Facebook), quiet hours, and where notifications are delivered.' },
  websearch: { title: 'Web Search', description: 'Search provider behavior and retrieval policy.' },
  workflow: { title: 'Workflows', description: 'Run concurrency and queueing, version snapshots, resume/approval links, and webhook deduplication.' },
}

function humanizeCategory(cat) {
  return String(cat || 'other')
    .replace(/[_-]+/g, ' ')
    .replace(/\b\w/g, (c) => c.toUpperCase())
}

const categoryEntries = computed(() =>
  Object.entries(byCategory.value)
    .map(([key, rows]) => ({
      key,
      rows,
      meta: CATEGORY_META[key] || {
        title: humanizeCategory(key),
        description: `${humanizeCategory(key)} configuration for the dashboard runtime.`,
      },
    }))
    .sort((a, b) => a.meta.title.localeCompare(b.meta.title))
)

const categoryGroups = [
  { title: 'Agent & models', keys: ['agent', 'router', 'embedder', 'memory', 'websearch'] },
  { title: 'Voice & messaging', keys: ['stt', 'tts', 'messaging', 'instagram'] },
  { title: 'Automation', keys: ['workflow', 'scheduler', 'watcher', 'crm'] },
  { title: 'Storage', keys: ['backup', 'retention'] },
]

const sectionGroups = computed(() => {
  const groups = new Map(categoryGroups.map(({ title }) => [title, []]))
  for (const { key, meta } of categoryEntries.value) {
    const title = categoryGroups.find(group => group.keys.includes(key))?.title || 'Other settings'
    if (!groups.has(title)) groups.set(title, [])
    groups.get(title).push({ id: `category:${key}`, title: meta.title })
  }
  groups.set('Tools', [
    { id: 'router:patterns', title: 'Router Patterns' },
    { id: 'router:test', title: 'Router Test' },
    { id: 'optimizer:panel', title: 'Self-Improvement' },
  ])
  return Array.from(groups, ([title, sections]) => ({ title, sections }))
    .filter(group => group.sections.length)
})

const editor = ref(null)
watch([activeSection, settingsSearch], () => {
  if (editor.value) editor.value.scrollTop = 0
}, { flush: 'post' })

const activeCategory = computed(() => {
  if (!activeSection.value.startsWith('category:')) return null
  const key = activeSection.value.slice('category:'.length)
  return categoryEntries.value.find((item) => item.key === key) || null
})

const searchActive = computed(() => settingsSearch.value.trim().length > 0)

// A query searches EVERY category, not just the selected one: matching rows
// are grouped per category so each keeps its own Save button. Row objects are
// the same references as byCategory, so drafts edited here persist.
const searchResults = computed(() => {
  const q = settingsSearch.value.trim().toLowerCase()
  if (!q) return []
  return categoryEntries.value
    .map((cat) => ({
      ...cat,
      rows: cat.rows.filter(
        (s) => s.key.toLowerCase().includes(q) || (s.description || '').toLowerCase().includes(q)
      ),
    }))
    .filter((cat) => cat.rows.length > 0)
})

// What the content column renders: all matching categories while searching,
// otherwise just the category picked in the sidebar.
const displayedCategories = computed(() => {
  if (searchActive.value) return searchResults.value
  return activeCategory.value ? [activeCategory.value] : []
})

useHeaderSearch('settings', {
  query: settingsSearch,
  placeholder: 'Search all settings…',
})

const showingPatterns = computed(() => activeSection.value === 'router:patterns')
const showingRouterTest = computed(() => activeSection.value === 'router:test')
const showingOptimizer = computed(() => activeSection.value === 'optimizer:panel')

const routerMatchCount = computed(() => testResult.value?.matched_tools?.length || 0)
const patternsDirty = computed(() => patternsText.value !== patternsOriginal.value)

// Dirty rows are counted against the FULL category (not just the rows visible
// under a search filter) because Save writes the whole category.
function dirtyCount(catKey) {
  return (byCategory.value[catKey] || []).filter((s) => s.draft !== s.value).length
}

watch([loaded, sectionGroups], ([ready, groups]) => {
  if (ready && !groups.some(group => group.sections.some(item => item.id === activeSection.value))) {
    activeSection.value = groups[0].sections[0].id
  }
})

async function load() {
  const [d, pData, mData] = await Promise.all([
    get('/settings'),
    get('/patterns'),
    get('/models').catch(() => ({ models: [] })),
  ])
  poolModels.value = mData.models || []
  const settings = d.settings || []
  const grouped = {}
  settings.forEach((s) => {
    if (s.category === 'providers') return
    const cat = s.category || 'other'
    if (!grouped[cat]) grouped[cat] = []
    grouped[cat].push({ ...s, draft: s.value })
  })
  byCategory.value = grouped

  const pats = pData.patterns || []
  patternsText.value = JSON.stringify(
    pats.map((p) => ({
      tool_name: p.tool_name,
      pattern: p.pattern,
      description: p.description || '',
      enabled: p.enabled,
    })),
    null,
    2
  )
  patternsOriginal.value = patternsText.value

  loaded.value = true
}

async function savePatterns() {
  let parsed
  try {
    parsed = JSON.parse(patternsText.value)
  } catch (_e) {
    return toast('Invalid JSON format', false)
  }
  const r = await put('/patterns/bulk', { patterns: parsed })
  toast(r.ok ? 'Patterns saved' : r.error, r.ok)
  if (r.ok) load()
}

async function testRouter() {
  if (!testMsg.value) return
  testResult.value = await post('/patterns/test', { message: testMsg.value })
}

async function saveCategory(cat) {
  const rows = byCategory.value[cat]
  let saved = 0
  const errors = []
  for (const s of rows) {
    if (s.draft === s.value) continue
    const r = await put(`/settings/${encodeURIComponent(s.key)}`, {
      value: s.draft,
    })
    if (r.ok) {
      s.value = s.draft
      saved += 1
    } else {
      errors.push(`${s.key}: ${r.error}`)
    }
  }

  if (errors.length) toast(`Errors: ${errors.join(', ')}`, false)
  else if (saved > 0) toast(`Saved ${saved} setting${saved > 1 ? 's' : ''}`, true)
  else toast('No changes to save', true)
}

async function runRetentionNow() {
  if (retentionRunning.value) return
  retentionRunning.value = true
  retentionResult.value = ''
  const r = await post('/retention/run')
  retentionRunning.value = false
  if (r.ok) {
    retentionResult.value = r.summary || 'Cleanup complete'
    toast('Cleanup complete', true)
  } else {
    toast(r.error || 'Cleanup failed', false)
  }
}

function selectSection(id) {
  activeSection.value = id
  settingsSearch.value = ''
}

// ── stt.model / tts.model dropdowns ─────────────────────────────────────────
// Audio models available at the CURRENT base_url draft of that group (saved or
// not), fetched from /audio/models: server-side daily prefetch cache first,
// live catalogue fetch on a miss. Free text always works — this only suggests.
// One factory, two instances: `kind` is both the settings category and the
// catalogue the endpoint filters to.
function useAudioModels(kind) {
  const models = ref([])
  const loading = ref(false)
  let fetchSeq = 0
  let fetchTimer = null

  const options = computed(() =>
    models.value.map((o) => ({
      value: o.id,
      name: o.id,
      description: o.label && o.label !== o.id ? o.label : '',
    }))
  )

  function draft(key) {
    const row = (byCategory.value[kind] || []).find((s) => s.key === key)
    return row ? String(row.draft || '') : ''
  }

  async function fetchModels() {
    const base = draft(`${kind}.base_url`).trim()
    if (!base) {
      models.value = []
      return
    }
    const seq = ++fetchSeq
    loading.value = true
    try {
      const r = await post('/audio/models', {
        kind,
        base_url: base,
        api_key: draft(`${kind}.api_key`).trim(),
      })
      if (seq !== fetchSeq) return // superseded by a newer request
      models.value = r && r.ok && Array.isArray(r.models) ? r.models : []
    } catch {
      if (seq === fetchSeq) models.value = []
    } finally {
      if (seq === fetchSeq) loading.value = false
    }
  }

  // Covers both the initial settings load ('' → stored value) and the user
  // typing a new platform URL into the field: refetch, debounced.
  watch(
    () => draft(`${kind}.base_url`),
    (next, prev) => {
      if (next === prev) return
      clearTimeout(fetchTimer)
      fetchTimer = setTimeout(fetchModels, 400)
    }
  )

  return { models, loading, options }
}

const { models: sttModels, loading: sttModelsLoading, options: sttCatalogueOptions } =
  useAudioModels('stt')
const { models: ttsModels, loading: ttsModelsLoading, options: ttsCatalogueOptions } =
  useAudioModels('tts')

// Router-pool models (role = "stt" / "tts" rows from the Models page) lead
// their dropdown: picking one writes the row's NAME into stt.model / tts.model
// and the backend then uses that row's own endpoint and key — nothing to type.
// The catalogue of the manually-entered base URL follows as free-text options.
const poolModels = ref([])

function poolOptions(role) {
  return poolModels.value
    .filter((m) => m.role === role)
    .map((m) => ({
      value: m.name,
      name: m.name,
      description: `pool · ${m.provider} · ${m.model_id}`,
    }))
}

const sttModelOptions = computed(() => [
  ...poolOptions('stt'),
  ...sttCatalogueOptions.value,
])
const ttsModelOptions = computed(() => [
  ...poolOptions('tts'),
  ...ttsCatalogueOptions.value,
])

const sttPoolCount = computed(() => poolOptions('stt').length)
const ttsPoolCount = computed(() => poolOptions('tts').length)

// ── Server Piper voices (shared by every device) ───────────────────────────
// The list is a directory scan on the agent, so it is always current. The
// picker writes tts.piper.voice; blank keeps the tts.model/first-installed
// fallback that piper_fallback_config already implements.
const piperVoices = ref([])
const piperInstalling = ref(false)
const piperInstallId = ref('')

const piperVoiceOptions = computed(() =>
  piperVoices.value.map((v) => ({ value: v.id, name: v.label || v.id }))
)

async function loadPiperVoices() {
  const r = await post('/audio/models', { kind: 'tts', base_url: 'piper' }).catch(() => null)
  piperVoices.value = r && Array.isArray(r.models) ? r.models : []
}

async function installPiperVoice() {
  const id = piperInstallId.value.trim()
  if (!id || piperInstalling.value) return
  piperInstalling.value = true
  const r = await post('/audio/piper/install', { voice: id }).catch((e) => ({ error: e.message }))
  piperInstalling.value = false
  if (r && r.ok) {
    piperVoices.value = Array.isArray(r.voices) ? r.voices : []
    piperInstallId.value = ''
    toast(`Installed Piper voice ${id}`, true)
  } else {
    toast(r?.error || 'Piper voice install failed', false)
  }
}

// ── On-device engine (per-device, localStorage — see ttsLocal.js) ──────────
// Not a server setting: every browser uses the service on its own machine.
// Leaving the URL alone keeps the default 127.0.0.1:8765, so an installed
// engine is picked up with nothing to configure.
const localCfg = ref(localTtsConfig())
const localEnabled = ref(localTtsEnabled())
const localVoices = ref([])
const localBusy = ref(false)
const localInstallId = ref('')
const localOnline = ref(false)
const localError = ref('')
const localPermission = ref('unknown')

const localVoiceOptions = computed(() =>
  localVoices.value.map((v) => ({ value: v.id, name: v.label || v.id }))
)

const localSpeakers = computed(() => {
  const voice = localVoices.value.find((v) => v.id === (localCfg.value.voice || 'default'))
  return Array.isArray(voice?.speakers) ? voice.speakers : []
})

function applyLocal() {
  setLocalTtsUrl(String(localCfg.value.url || '').trim())
  setLocalTtsVoice(localCfg.value.voice || '')
  setLocalTtsSid(localCfg.value.sid === '' ? null : localCfg.value.sid)
  setLocalTtsSpeed(localCfg.value.speed === '' ? null : localCfg.value.speed)
}

function onLocalEnabledChange() {
  setLocalTtsEnabled(localEnabled.value)
  // The checkbox click is a user activation, so Chrome can show its Local
  // Network Access prompt now instead of silently denying a reply-time probe.
  if (localEnabled.value) enableLocal()
}

// Picking another voice changes the speaker list, so reset the speaker to the
// engine's default instead of sending a sid the new voice may not have.
function onLocalVoiceChange() {
  localCfg.value.sid = 0
  applyLocal()
}

async function loadLocalVoices() {
  localBusy.value = true
  const r = await listLocalVoices()
  localBusy.value = false
  if (r.error) {
    localVoices.value = []
    localOnline.value = false
    localError.value = r.error
    return
  }
  localOnline.value = true
  localError.value = ''
  localVoices.value = Array.isArray(r.voices) ? r.voices : []
  if (!localCfg.value.voice && r.current) localCfg.value.voice = r.current
}

// Must be called from a click: Chrome only shows the Local Network Access
// prompt while the user is interacting with the page.
async function enableLocal() {
  await loadLocalVoices()
  localPermission.value = await localNetworkPermission()
}

async function installDeviceVoice() {
  const id = localInstallId.value.trim()
  if (!id || localBusy.value) return
  localBusy.value = true
  const r = await installLocalVoice(id)
  localBusy.value = false
  if (r && !r.error) {
    localInstallId.value = ''
    toast(`Installed on-device voice ${id}`, true)
    await loadLocalVoices()
    localCfg.value.voice = id
    onLocalVoiceChange()
  } else {
    localOnline.value = false
    localError.value = r?.error || 'On-device voice install failed'
    localPermission.value = await localNetworkPermission()
    toast(localError.value, false)
  }
}

function isSecret(s) {
  // Only string values can be secrets — int knobs like max_total_tokens or
  // resume_token_default_ttl_secs must not be masked just for containing "token".
  if (s.value_type !== 'string') return false
  const k = s.key.toLowerCase()
  return k.includes('key') || k.includes('token') || k.includes('password')
}

function isPrompt(key) {
  const k = key.toLowerCase()
  return k.includes('prompt') || k.includes('instruction')
}

onMounted(load)
onMounted(async () => {
  loadPiperVoices()
  localPermission.value = await localNetworkPermission()
  // Do not probe on mount while Chrome still has to prompt (or has blocked)
  // local network access: a gesture-free fetch spends the permission and the
  // panel then looks like the engine is missing. 'unknown' has no such gate.
  if (localPermission.value === 'granted' || localPermission.value === 'unknown') {
    loadLocalVoices()
  }
})
</script>

<template>
  <div class="page-wrap settings-page">
    <div class="set-layout">
      <label class="set-section-picker">
        Settings section
        <select
          :value="searchActive ? '' : activeSection"
          @change="selectSection($event.target.value)"
        >
          <option
            v-if="searchActive"
            disabled
            value=""
          >Search results</option>
          <optgroup
            v-for="group in sectionGroups"
            :key="group.title"
            :label="group.title"
          >
            <option
              v-for="section in group.sections"
              :key="section.id"
              :value="section.id"
            >{{ section.title }}</option>
          </optgroup>
        </select>
      </label>
      <nav
        class="set-rail"
        aria-label="Settings sections"
      >
        <h1>Settings</h1>
        <div
          v-for="group in sectionGroups"
          :key="group.title"
          class="set-rail-group"
        >
          <h2>{{ group.title }}</h2>
          <button
            v-for="section in group.sections"
            :key="section.id"
            type="button"
            class="set-rail-btn"
            :class="{ active: !searchActive && section.id === activeSection }"
            :aria-current="!searchActive && section.id === activeSection ? 'page' : undefined"
            @click="selectSection(section.id)"
          >
            {{ section.title }}
          </button>
        </div>
      </nav>

      <div
        ref="editor"
        class="set-content"
      >
        <h2
          v-if="searchActive && displayedCategories.length"
          class="set-search-title"
        >
          Search results
        </h2>
        <div
          v-if="searchActive && displayedCategories.length === 0"
          class="empty-state"
        >
          <p class="empty-title">
            No matching settings
          </p>
          <p class="empty-hint">
            Nothing matches "{{ settingsSearch.trim() }}". Try a different term.
          </p>
        </div>

        <section
          v-for="cat in displayedCategories"
          :key="cat.key"
          class="panel set-panel"
        >
          <div class="panel-head">
            <h2 class="panel-title">
              {{ cat.meta.title }}
            </h2>
            <div class="set-head-actions">
              <template v-if="cat.key === 'retention'">
                <span
                  v-if="retentionResult"
                  class="set-note"
                  :title="retentionResult"
                >{{ retentionResult }}</span>
                <button
                  class="btn btn-ghost"
                  :disabled="retentionRunning"
                  @click="runRetentionNow"
                >
                  {{ retentionRunning ? 'Running…' : 'Run cleanup' }}
                </button>
              </template>
              <button
                class="btn"
                :class="dirtyCount(cat.key) ? 'btn-save' : 'btn-ghost'"
                :disabled="!dirtyCount(cat.key)"
                @click="saveCategory(cat.key)"
              >
                {{ dirtyCount(cat.key) ? `Save ${dirtyCount(cat.key)}` : 'Saved' }}
              </button>
            </div>
          </div>

          <p class="set-cat-desc">
            {{ cat.meta.description }}
          </p>

          <div class="row-list">
            <div
              v-for="s in cat.rows"
              :key="s.key"
              class="list-row set-row"
            >
              <div
                class="set-row-grid"
                :class="{ stacked: isPrompt(s.key) }"
              >
                <div class="set-copy">
                  <span class="set-key">
                    <span
                      v-if="s.draft !== s.value"
                      class="set-dirty-dot"
                    />{{ s.key }}
                  </span>
                  <p
                    v-if="s.description"
                    class="row-desc"
                  >
                    {{ s.description }}
                  </p>
                </div>

                <div class="set-control">
                  <div
                    v-if="s.key === 'stt.model'"
                    class="set-stt-model"
                  >
                    <SearchableSelect
                      v-model="s.draft"
                      :options="sttModelOptions"
                      :allow-custom-value="true"
                      placeholder="e.g. whisper-large-v3-turbo"
                    />
                    <span
                      v-if="sttModelsLoading"
                      class="set-stt-note"
                    >loading models…</span>
                    <span
                      v-else-if="sttPoolCount"
                      class="set-stt-note"
                    >{{ sttPoolCount }} pool model{{ sttPoolCount === 1 ? '' : 's' }} (role=stt on the Models page) — pick one, no base URL or key needed</span>
                    <span
                      v-else-if="sttModels.length"
                      class="set-stt-note"
                    >{{ sttModels.length }} available from base URL</span>
                    <span
                      v-else
                      class="set-stt-note"
                    >add role=stt models on the Models page, or set stt.base_url to list models</span>
                  </div>

                  <div
                    v-else-if="s.key === 'tts.piper.voice'"
                    class="set-stt-model"
                  >
                    <SearchableSelect
                      v-model="s.draft"
                      :options="piperVoiceOptions"
                      :allow-custom-value="true"
                      placeholder="First installed voice"
                    />
                    <div class="set-inline">
                      <input
                        v-model="piperInstallId"
                        class="set-input"
                        placeholder="install: en_US-amy-medium"
                        @keydown.enter="installPiperVoice"
                      >
                      <button
                        class="btn btn-ghost"
                        :disabled="piperInstalling || !piperInstallId.trim()"
                        @click="installPiperVoice"
                      >
                        {{ piperInstalling ? 'Installing…' : 'Install' }}
                      </button>
                    </div>
                    <span class="set-stt-note">
                      {{ piperVoices.length }} installed · blank = tts.model, then the first voice · downloads from the sherpa-onnx catalogue
                    </span>
                  </div>

                  <div
                    v-else-if="s.key === 'tts.model'"
                    class="set-stt-model"
                  >
                    <SearchableSelect
                      v-model="s.draft"
                      :options="ttsModelOptions"
                      :allow-custom-value="true"
                      placeholder="e.g. playai-tts"
                    />
                    <span
                      v-if="ttsModelsLoading"
                      class="set-stt-note"
                    >loading models…</span>
                    <span
                      v-else-if="ttsPoolCount"
                      class="set-stt-note"
                    >{{ ttsPoolCount }} pool model{{ ttsPoolCount === 1 ? '' : 's' }} (role=tts on the Models page) — pick one, no base URL or key needed</span>
                    <span
                      v-else-if="ttsModels.length"
                      class="set-stt-note"
                    >{{ ttsModels.length }} available from base URL</span>
                    <span
                      v-else
                      class="set-stt-note"
                    >add role=tts models on the Models page, or set tts.base_url to list models — local Piper fills in when they fail</span>
                  </div>

                  <textarea
                    v-else-if="isPrompt(s.key)"
                    v-model="s.draft"
                    class="set-input set-input-lg"
                    spellcheck="false"
                    placeholder="Enter prompt instructions"
                  />

                  <input
                    v-else-if="isSecret(s)"
                    v-model="s.draft"
                    type="password"
                    class="set-input"
                    placeholder="Hidden value"
                  >

                  <button
                    v-else-if="s.value_type === 'bool'"
                    class="switch"
                    type="button"
                    role="switch"
                    :aria-checked="s.draft === 'true' ? 'true' : 'false'"
                    :aria-label="`Toggle ${s.key}`"
                    @click="s.draft = s.draft === 'true' ? 'false' : 'true'"
                  />

                  <input
                    v-else-if="s.value_type === 'int'"
                    v-model="s.draft"
                    type="number"
                    step="1"
                    class="set-input"
                    placeholder="0"
                  >

                  <input
                    v-else
                    v-model="s.draft"
                    type="text"
                    class="set-input"
                    placeholder="Value"
                  >
                </div>
              </div>
            </div>

            <div
              v-if="cat.key === 'tts' && !searchActive"
              class="list-row set-row"
            >
              <div class="set-row-grid stacked">
                <div class="set-copy">
                  <span class="set-key">on-device voice (this computer)</span>
                  <p class="row-desc">
                    Optional local engine that speaks before the server, so replies stay free, offline and low-latency. Install it with tools/local-tts/install.sh; with the default URL it is detected automatically. Switch it off here to use only the server voices. Voice, speaker and speed are stored in this browser only — every device can differ. Unavailable or failing, replies use the server ladder above.
                  </p>
                </div>
                <div class="set-control">
                  <div class="set-stt-model">
                    <div class="set-inline">
                      <button
                        class="switch"
                        type="button"
                        role="switch"
                        :aria-checked="localEnabled ? 'true' : 'false'"
                        aria-label="Use the on-device voice engine"
                        @click="localEnabled = !localEnabled; onLocalEnabledChange()"
                      />
                      <span class="set-stt-note">
                        {{ localEnabled ? 'speaking through this device first' : 'off — the server voices above are used' }}
                      </span>
                    </div>
                    <div class="set-inline">
                      <input
                        v-model="localCfg.url"
                        class="set-input"
                        placeholder="http://127.0.0.1:8765"
                        @change="applyLocal"
                      >
                      <select
                        v-model="localCfg.voice"
                        class="set-input"
                        @change="onLocalVoiceChange"
                      >
                        <option value="">
                          Engine default
                        </option>
                        <option
                          v-for="v in localVoiceOptions"
                          :key="v.value"
                          :value="v.value"
                        >
                          {{ v.name }}
                        </option>
                      </select>
                    </div>
                    <div class="set-inline">
                      <select
                        v-model.number="localCfg.sid"
                        class="set-input"
                        @change="applyLocal"
                      >
                        <option :value="null">
                          Default speaker
                        </option>
                        <option
                          v-for="sp in localSpeakers"
                          :key="sp.id"
                          :value="sp.id"
                        >
                          {{ sp.label }}
                        </option>
                      </select>
                      <input
                        v-model.number="localCfg.speed"
                        type="number"
                        min="0.5"
                        max="2"
                        step="0.05"
                        class="set-input"
                        placeholder="speed"
                        @change="applyLocal"
                      >
                    </div>
                    <div class="set-inline">
                      <input
                        v-model="localInstallId"
                        class="set-input"
                        placeholder="install: en_US-amy-medium"
                        @keydown.enter="installDeviceVoice"
                      >
                      <button
                        class="btn btn-ghost"
                        :disabled="localBusy || !localInstallId.trim()"
                        @click="installDeviceVoice"
                      >
                        {{ localBusy ? 'Working…' : 'Install' }}
                      </button>
                    </div>
                    <div
                      v-if="!localOnline && !localBusy"
                      class="set-inline"
                    >
                      <button
                        class="btn btn-ghost"
                        @click="enableLocal"
                      >
                        {{ localPermission === 'prompt' ? 'Enable on-device engine' : 'Retry connection' }}
                      </button>
                    </div>
                    <span class="set-stt-note">
                      <template v-if="localBusy">
                        checking engine…
                      </template>
                      <template v-else-if="localOnline">
                        {{ localVoices.length }} voice{{ localVoices.length === 1 ? '' : 's' }} available on this device · downloads from the sherpa-onnx catalogue
                      </template>
                      <template v-else-if="localPermission === 'denied'">
                        local network access is blocked for this site — allow it in the browser's site controls (address-bar icon), then Retry
                      </template>
                      <template v-else-if="localPermission === 'prompt'">
                        click Enable to let this page reach the engine on 127.0.0.1
                      </template>
                      <template v-else>
                        {{ localError || 'on-device engine not reachable' }}
                      </template>
                    </span>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </section>

        <section
          v-if="!searchActive && showingPatterns"
          class="panel set-panel"
        >
          <div class="panel-head">
            <h2 class="panel-title">
              Router Patterns
            </h2>
            <button
              class="btn"
              :class="patternsDirty ? 'btn-save' : 'btn-ghost'"
              :disabled="!patternsDirty"
              @click="savePatterns"
            >
              {{ patternsDirty ? 'Save' : 'Saved' }}
            </button>
          </div>

          <p class="set-cat-desc">
            Pattern rules as JSON — each rule takes `tool_name`, `pattern`, and optional metadata.
          </p>

          <textarea
            v-model="patternsText"
            class="set-code-editor"
            spellcheck="false"
          />
        </section>

        <section
          v-if="!searchActive && showingRouterTest"
          class="panel set-panel"
        >
          <div class="panel-head">
            <h2 class="panel-title">
              Router Test
            </h2>
            <span class="panel-count">{{ routerMatchCount }} matches</span>
          </div>

          <p class="set-cat-desc">
            Check how a message is routed before it reaches the agent runtime.
          </p>

          <div class="set-test-body">
            <div class="set-test-input">
              <input
                v-model="testMsg"
                type="text"
                class="set-input"
                placeholder="Type a message to test routing"
                @keydown.enter="testRouter"
              >
              <button
                class="btn btn-primary"
                @click="testRouter"
              >
                Run
              </button>
            </div>

            <template v-if="testResult">
              <div class="set-test-row">
                <span class="set-test-label">tier</span>
                <span class="mono-chip">{{ testResult.routing_info?.tier || '?' }}</span>
              </div>
              <div class="set-test-row">
                <span class="set-test-label">tools</span>
                <div class="chip-row set-test-chips">
                  <template v-if="testResult.matched_tools?.length">
                    <span
                      v-for="t in testResult.matched_tools"
                      :key="t"
                      class="mono-chip"
                    >{{ t }}</span>
                  </template>
                  <span
                    v-else
                    class="set-test-none"
                  >none</span>
                </div>
              </div>
            </template>
            <p
              v-else
              class="set-test-hint"
            >
              Run a message through the router to inspect its tier and matching tools.
            </p>
          </div>
        </section>

        <section
          v-if="!searchActive && showingOptimizer"
          class="panel set-panel"
        >
          <SelfImprovementPanel />
        </section>
      </div>
    </div>
  </div>
</template>

<style scoped>
.settings-page {
  display: flex;
  flex: 1 1 0;
  min-height: 0;
}

.set-section-picker { display: none; }

.set-layout {
  display: grid;
  grid-template-columns: clamp(205px, 18vw, 260px) minmax(0, 1fr);
  flex: 1;
  min-width: 0;
  min-height: 0;
}

.set-rail,
.set-content {
  overflow: auto;
  overscroll-behavior: contain;
  scrollbar-gutter: stable;
}

.set-rail {
  padding: 24px 14px;
  background: var(--surface);
  border-right: 1px solid var(--border);
}

.set-rail h1 {
  margin: 0 10px 20px;
  font-size: 1.4rem;
}

.set-rail-group + .set-rail-group {
  margin-top: 18px;
  padding-top: 14px;
  border-top: 1px solid var(--border);
}

.set-rail-group h2 {
  margin: 0 10px 6px;
  font-size: .78rem;
  font-weight: 650;
  color: var(--text);
}

.set-rail-btn {
  display: block;
  width: 100%;
  padding: 8px 11px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--muted);
  font: inherit;
  font-size: .84rem;
  text-align: left;
  cursor: pointer;
}

.set-rail-btn:hover {
  background: var(--surface2);
  color: var(--text);
}

.set-rail-btn.active {
  background: var(--accentDim);
  color: var(--accent);
  box-shadow: inset 3px 0 var(--accent);
  font-weight: 600;
}

.set-content {
  min-width: 0;
  padding: clamp(20px, 3vw, 48px);
}

.set-content > * {
  max-width: 920px;
  margin-inline: auto;
}

.set-content > * + * { margin-top: 20px; }

.set-panel > .panel-head {
  flex-wrap: wrap;
  gap: 12px;
}

.set-panel > .panel-head .panel-title,
.set-search-title {
  font-size: clamp(1.3rem, 2vw, 1.8rem);
  line-height: 1.2;
}

.set-head-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.set-note {
  max-width: min(340px, 100%);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono);
  font-size: 0.66rem;
  color: var(--muted);
}

.set-cat-desc {
  margin: 0;
  padding: 10px 16px;
  border-bottom: 1px solid color-mix(in srgb, var(--border) 55%, transparent);
  font-size: .86rem;
  line-height: 1.55;
  color: var(--muted);
}

/* ── Setting rows ─────────────────────────────────────────────────────────── */
.set-row-grid {
  display: grid;
  grid-template-columns: minmax(0, 1.1fr) minmax(200px, 0.9fr);
  gap: 8px 24px;
  align-items: center;
}

.set-row-grid.stacked {
  grid-template-columns: 1fr;
}

.set-copy {
  min-width: 0;
}

.set-key {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-family: var(--font-mono);
  font-size: 0.76rem;
  font-weight: 600;
  color: var(--text);
  overflow-wrap: anywhere;
}

.set-dirty-dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: var(--accent);
  flex-shrink: 0;
}

.set-control {
  display: flex;
  justify-content: flex-end;
  min-width: 0;
}

.set-row-grid.stacked .set-control {
  justify-content: stretch;
}

.set-input {
  width: 100%;
  padding: 6px 10px;
  font-size: 0.78rem;
  font-family: var(--font-mono);
}

.set-input-lg {
  min-height: 150px;
  resize: vertical;
  line-height: 1.6;
}

/* ── stt.model dropdown ───────────────────────────────────────────────────── */
.set-stt-model {
  display: flex;
  flex-direction: column;
  gap: 4px;
  width: 100%;
  min-width: 0;
}

.set-stt-note {
  font-family: var(--font-mono);
  font-size: 0.62rem;
  color: var(--muted);
  text-align: right;
}

.set-inline {
  display: flex;
  align-items: center;
  gap: 6px;
}

.set-inline .set-input {
  flex: 1;
  min-width: 0;
}

/* ── Patterns editor: the panel IS the editor, no inner frame ─────────────── */
.set-code-editor {
  display: block;
  width: 100%;
  min-height: 380px;
  padding: 14px 16px;
  border: 0 !important;
  border-radius: 0 !important;
  background: transparent !important;
  font-family: var(--font-mono);
  font-size: 0.76rem;
  line-height: 1.7;
  resize: vertical;
}

.set-code-editor:focus {
  box-shadow: none !important;
}

/* ── Router test ──────────────────────────────────────────────────────────── */
.set-test-body {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 14px 16px 16px;
}

.set-test-input {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 8px;
}

.set-test-row {
  display: flex;
  align-items: baseline;
  gap: 14px;
}

.set-test-label {
  min-width: 44px;
  font-family: var(--font-mono);
  font-size: 0.66rem;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--muted);
}

.set-test-chips {
  margin-top: 0;
}

.set-test-none,
.set-test-hint {
  font-family: var(--font-mono);
  font-size: 0.7rem;
  color: var(--muted);
}

.set-test-hint {
  margin: 0;
}

@media (max-width: 960px) {
  .set-layout {
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: auto minmax(0, 1fr);
  }

  .set-rail { display: none; }
  .set-section-picker {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 16px;
    background: var(--header-bg);
    border-bottom: 1px solid var(--border);
    color: var(--muted);
    font-size: .8rem;
    font-weight: 600;
  }
  .set-section-picker select { min-width: 0; flex: 1; color: var(--text); }
  .set-content { padding: 16px; }

  .set-row-grid {
    grid-template-columns: 1fr;
  }

  .set-control {
    justify-content: flex-start;
  }
}
</style>
