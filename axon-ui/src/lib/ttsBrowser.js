// Per-device browser TTS: replies are synthesized in THIS browser with the
// sherpa-onnx WebAssembly engine instead of on the server, so the small VPS
// never spends RAM/CPU on voice work. Deliberately localStorage-backed, NOT
// server settings — like voiceTuning.js, the choice is per-device (a phone may
// stay on server TTS while the laptop runs its own voice).
//
// Voice bundles live on the server at static/sherpa-tts/<voice>/ (built once by
// deploy/build-browser-tts.sh) and the browser caches them after the first
// download, so it's "set up on first visit, works from then on".
//
// The ladder stays intact: when a browser voice is selected, synthBlob() is
// tried first and returns null on ANY failure (no bundle, engine error, abort),
// letting every caller fall through to the server /audio/speech path and then
// speechSynthesis exactly as before.
const KEY = 'axon-browser-tts-voice'

export function browserVoiceId() {
  try {
    return localStorage.getItem(KEY) || ''
  } catch {
    return ''
  }
}

export function setBrowserVoice(id) {
  try {
    if (id) localStorage.setItem(KEY, id)
    else localStorage.removeItem(KEY)
  } catch {
    // storage unavailable (private mode) — the voice just won't persist
  }
  resetWorker()
}

// The deployed voice list (written by deploy/build-browser-tts.sh). Empty when
// no bundles are deployed yet — Settings shows a setup hint instead.
export async function listBrowserVoices() {
  try {
    const r = await fetch('/sherpa-tts/voices.json')
    if (r.ok) return await r.json()
  } catch {
    // server unreachable / not deployed
  }
  return []
}

export function browserVoiceEnabled() {
  return !!browserVoiceId()
}

let worker = null
let workerVoice = ''
let readyPromise = null
let readyResolve = null
let readyReject = null
let seq = 0
const pending = new Map() // generation id -> { resolve, reject }

function resetWorker() {
  if (worker) worker.terminate()
  worker = null
  workerVoice = ''
  readyPromise = null
  for (const { reject } of pending.values()) reject(new Error('aborted'))
  pending.clear()
}

// One worker per voice; switching voices (or a dead worker) respawns it. The
// engine is synchronous inside the worker, so concurrent generates simply
// queue — no re-entrancy to manage.
function acquire(voice) {
  if (worker && workerVoice === voice) return worker
  resetWorker()
  workerVoice = voice
  worker = new Worker('/tts/axon-tts-worker.js')
  worker.onmessage = ({ data }) => {
    if (data.type === 'ready') {
      readyResolve()
    } else if (data.type === 'error' && data.id === undefined) {
      // Init failed (bundle missing, bad config) — voice unusable right now.
      // Drop the worker so a later call respawns fresh, e.g. after the bundle
      // is deployed.
      readyReject(new Error(data.message))
      resetWorker()
    } else if (data.type === 'result') {
      pending.get(data.id)?.resolve(data.wav)
      pending.delete(data.id)
    } else if (data.type === 'error') {
      pending.get(data.id)?.reject(new Error(data.message))
      pending.delete(data.id)
    }
  }
  worker.onerror = (e) => {
    // Loader/wasm failure (404 bundle, OOM): fail everything in flight so
    // callers fall back, and respawn fresh on the next call.
    readyReject(new Error(e?.message || 'tts worker failed'))
    resetWorker()
  }
  readyPromise = new Promise((res, rej) => {
    readyResolve = res
    readyReject = rej
  })
  worker.postMessage({ type: 'init', voice })
  return worker
}

// Synthesize text with the selected browser voice. Resolves a WAV Blob, or
// null when no voice is selected, the bundle can't load, synthesis fails, or
// the signal aborts — callers treat null as "use the server ladder".
export async function synthBlob(text, { signal, sid = 0, speed = 1.0 } = {}) {
  const voice = browserVoiceId()
  if (!voice || !text) return null
  try {
    const w = acquire(voice)
    if (signal?.aborted) return null
    signal?.addEventListener('abort', () => {
      // Tear the engine down only when a generation is actually in flight —
      // an abort after playback ended should leave the warm engine alone.
      if (pending.size) resetWorker()
    }, { once: true })
    await readyPromise // first use waits out the engine + voice download
    const id = ++seq
    const wav = await new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject })
      w.postMessage({ type: 'generate', id, text, sid, speed })
    })
    return new Blob([wav], { type: 'audio/wav' })
  } catch {
    return null
  }
}
