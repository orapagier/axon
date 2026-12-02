// Optional on-device TTS: the dashboard probes a small native service on
// 127.0.0.1 (crates/axon-local-tts) and uses it before the server ladder.
// Loopback is a secure context even on an HTTPS dashboard, so the probe works
// without mixed-content workarounds. Every call is bounded and returns null on
// any failure — callers then use the server's Piper/cloud path exactly as
// before.
const URL_KEY = 'axon-local-tts-url'
const VOICE_KEY = 'axon-local-tts-voice'
const SID_KEY = 'axon-local-tts-sid'
const SPEED_KEY = 'axon-local-tts-speed'
const ENABLED_KEY = 'axon-local-tts-enabled'
const DEFAULT_URL = 'http://127.0.0.1:8765'
const PROBE_MS = 800
// Long enough for a cold Piper load (<1s) or a slow Kokoro sentence (~3.5s),
// short enough that a wedged engine falls through to the server mid-reply.
const SYNTH_MS = 4000
const READY_TTL_MS = 60000
const OFFLINE_TTL_MS = 10000
const VOICES_MS = 2500
const INSTALL_MS = 10 * 60 * 1000

export function localTtsUrl() {
  try {
    return localStorage.getItem(URL_KEY) || DEFAULT_URL
  } catch {
    return DEFAULT_URL
  }
}

export function localTtsConfig() {
  const num = (key) => {
    try {
      const raw = localStorage.getItem(key)
      return raw === null || raw === '' ? null : Number(raw)
    } catch {
      return null
    }
  }
  return {
    url: localTtsUrl(),
    voice: localStorageValue(VOICE_KEY),
    sid: num(SID_KEY),
    speed: num(SPEED_KEY),
  }
}

function localStorageValue(key) {
  try {
    return localStorage.getItem(key) || ''
  } catch {
    return ''
  }
}

export function setLocalTtsUrl(url) {
  setStored(URL_KEY, url === DEFAULT_URL ? '' : url)
  resetLocalTts()
}

export function setLocalTtsVoice(voice) {
  setStored(VOICE_KEY, voice || '')
}

// `null` clears the override (the engine's own default speaker is used).
export function setLocalTtsSid(sid) {
  setStored(SID_KEY, sid === null || sid === undefined || Number.isNaN(Number(sid)) ? '' : String(sid))
}

export function setLocalTtsSpeed(speed) {
  setStored(SPEED_KEY, speed === null || speed === undefined || Number.isNaN(Number(speed)) ? '' : String(speed))
}

// Per-device switch for the on-device engine. On by default so an installed
// service is picked up with nothing to configure; off means speech never
// probes or calls it (the Settings panel can still list/install voices).
export function localTtsEnabled() {
  try {
    return localStorage.getItem(ENABLED_KEY) !== '0'
  } catch {
    return true
  }
}

export function setLocalTtsEnabled(on) {
  setStored(ENABLED_KEY, on ? '' : '0')
  resetLocalTts()
}

function setStored(key, value) {
  try {
    if (value) localStorage.setItem(key, value)
    else localStorage.removeItem(key)
  } catch {
    // storage unavailable (private mode) — settings just won't persist
  }
}

let lastProbe = 0
let lastResult = false
let inflight = null

export function localTtsStatus() {
  if (!lastProbe) return 'unknown'
  return lastResult ? 'ready' : 'offline'
}

export function resetLocalTts() {
  lastProbe = 0
  lastResult = false
  inflight = null
}

// A caller abort and a hard timeout share one signal, so a hung local engine
// can never hold up the reply longer than SYNTH_MS.
function linkedSignal(parent, ms) {
  const ctrl = new AbortController()
  const timer = setTimeout(() => ctrl.abort(new Error('timeout')), ms)
  const forward = () => ctrl.abort(parent.reason)
  if (parent) {
    if (parent.aborted) ctrl.abort(parent.reason)
    else parent.addEventListener('abort', forward, { once: true })
  }
  return {
    signal: ctrl.signal,
    done() {
      clearTimeout(timer)
      parent?.removeEventListener('abort', forward)
    },
  }
}

// Probe once per page (or after the offline TTL) so a missing daemon costs one
// fast connection-refused, not a delay on every sentence.
export async function probeLocal(force = false) {
  if (!localTtsEnabled()) {
    lastProbe = Date.now()
    lastResult = false
    return false
  }
  const ttl = lastResult ? READY_TTL_MS : OFFLINE_TTL_MS
  if (!force && lastProbe && Date.now() - lastProbe < ttl) return lastResult
  if (inflight) return inflight
  // Chrome's Local Network Access prompt needs a user activation. A reply-time
  // probe has none, so asking here would spend the permission on a silent
  // denial (and block the Settings panel from ever prompting). Until the user
  // enables the engine from Settings, the server ladder speaks instead.
  const permission = await localNetworkPermission()
  if (permission === 'prompt' || permission === 'denied') {
    lastProbe = Date.now()
    lastResult = false
    return false
  }
  lastProbe = Date.now()
  inflight = (async () => {
    const { signal, done } = linkedSignal(null, PROBE_MS)
    try {
      const res = await fetch(`${localTtsUrl()}/health`, {
        signal,
        cache: 'no-store',
      })
      lastResult = res.ok
    } catch {
      lastResult = false
    } finally {
      done()
    }
    return lastResult
  })()
  try {
    return await inflight
  } finally {
    inflight = null
  }
}

// Synthesize with the local engine. Returns a WAV Blob, or null when the
// service is absent, slow, or errors — never throws, so callers can fall
// through without a try/catch around the whole ladder. Voice/sid/speed come
// from the per-device Settings panel unless the caller overrides them.
export async function synthLocal(text, { signal, voice, sid, speed } = {}) {
  if (!text || !localTtsEnabled() || !(await probeLocal())) return null
  const config = localTtsConfig()
  const body = {
    text,
    voice: voice ?? config.voice,
    sid: sid ?? config.sid,
    speed: speed ?? config.speed,
  }
  if (body.voice === '') delete body.voice
  if (body.sid === null || body.sid === undefined) delete body.sid
  if (body.speed === null || body.speed === undefined || body.speed <= 0) delete body.speed
  const { signal: local, done } = linkedSignal(signal, SYNTH_MS)
  try {
    const res = await fetch(`${localTtsUrl()}/speak`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
      signal: local,
    })
    if (!res.ok) throw new Error(`local TTS HTTP ${res.status}`)
    return await res.blob()
  } catch {
    // A user stop is not an engine failure; don't punish the next sentence.
    if (!signal?.aborted) {
      lastResult = false
      lastProbe = Date.now()
    }
    return null
  } finally {
    done()
  }
}

export function listLocalVoices() {
  return localJson('/voices', { method: 'GET' }, VOICES_MS)
}

export function installLocalVoice(voice) {
  return localJson('/voices/install', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ voice: String(voice || '').trim() }),
  }, INSTALL_MS)
}

// Chrome gates public-site → loopback requests behind the Local Network Access
// permission. Querying it first lets the Settings panel wait for a click (the
// prompt needs user activation) instead of spending the permission on a mount
// probe. 'unknown' = browser without the permission; the PNA preflight decides.
export async function localNetworkPermission() {
  try {
    const status = await navigator.permissions.query({ name: 'local-network-access' })
    return status.state
  } catch {
    return 'unknown'
  }
}

async function localJson(path, init, timeout) {
  const { signal, done } = linkedSignal(null, timeout)
  try {
    const res = await fetch(`${localTtsUrl()}${path}`, { ...init, signal })
    const data = await res.json().catch(() => null)
    if (!res.ok) {
      return { error: data?.error || `local TTS HTTP ${res.status}` }
    }
    return data || {}
  } catch (e) {
    return {
      error: `cannot reach ${localTtsUrl()} — ${e?.message || 'network error'}; allow Local network access for this site, then retry`,
      network: true,
    }
  } finally {
    done()
  }
}
