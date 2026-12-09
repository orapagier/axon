import { postRaw } from './api.js'
import { synthLocal } from './ttsLocal.js'

// "Uh-huh?" is pronounced as a word by both local and hosted voices.
const WAKE_ACKS = ["I'm listening.", 'Uh-huh?', 'Yes?']
const cachedUrls = new Map()
const pending = new Set()

async function fetchWakeAck(phrase) {
  let blob = await synthLocal(phrase)
  if (!blob) {
    const res = await postRaw('/audio/speech', { text: phrase })
    if (!res.ok || !res.headers.get('content-type')?.startsWith('audio/')) return
    blob = await res.blob()
  }
  if (blob.size) cachedUrls.set(phrase, URL.createObjectURL(blob))
}

export function prefetchWakeAck() {
  for (const phrase of WAKE_ACKS) {
    if (cachedUrls.has(phrase) || pending.has(phrase)) continue
    pending.add(phrase)
    fetchWakeAck(phrase).catch(() => {}).finally(() => pending.delete(phrase))
  }
}

let activePrompt = null // { stop() } for the phrase currently coming out
let promptSeq = 0

// Invalidate both active playback and a fallback waiting for play() to settle.
export function stopPrompt() {
  promptSeq += 1
  const p = activePrompt
  activePrompt = null
  if (p) p.stop()
}

function playCached(phrase) {
  const cachedUrl = cachedUrls.get(phrase)
  if (!cachedUrl) return Promise.resolve(false)
  return new Promise((resolve) => {
    const el = new Audio(cachedUrl)
    let watchdog = null
    const done = (ok) => {
      clearTimeout(watchdog)
      el.onplaying = el.onended = el.onerror = null
      if (activePrompt === handle) activePrompt = null
      resolve(ok)
    }
    const handle = {
      stop(ok = true) {
        try {
          el.pause()
        } catch {
          // element already torn down — nothing to silence
        }
        done(ok)
      },
    }
    // The watchdog resolves even if the element never fires ended/error
    // and actually stops playback if the completion event never arrives.
    watchdog = setTimeout(() => handle.stop(false), 5000)
    el.onplaying = () => {
      clearTimeout(watchdog)
      const duration = Number.isFinite(el.duration) ? el.duration * 1000 : 5000
      watchdog = setTimeout(() => handle.stop(), duration + 1000)
    }
    el.onended = () => done(true)
    el.onerror = () => done(false)
    activePrompt = handle
    el.play().catch(() => done(false)) // autoplay blocked before any gesture
  })
}

function playSynthesis(phrase) {
  if (typeof window === 'undefined' || (!window.speechSynthesis || typeof SpeechSynthesisUtterance === 'undefined')) {
    return Promise.resolve(false)
  }
  return new Promise((resolve) => {
    const synth = window.speechSynthesis
    const u = new SpeechSynthesisUtterance(phrase)
    let watchdog = null
    const finish = (ok) => {
      clearTimeout(watchdog)
      u.onstart = u.onend = u.onerror = null
      if (activePrompt === handle) activePrompt = null
      resolve(ok)
    }
    const handle = {
      stop(ok = true) {
        finish(ok)
        synth.cancel()
      },
    }
    watchdog = setTimeout(() => handle.stop(false), 5000)
    u.onstart = () => {
      clearTimeout(watchdog)
      watchdog = setTimeout(() => handle.stop(), 5000)
    }
    u.onend = () => finish(true)
    u.onerror = () => finish(false) // e.g. 'not-allowed' before any gesture
    activePrompt = handle
    try {
      synth.speak(u)
      synth.resume()
    } catch {
      finish(false)
    }
  })
}

// Resolve when the cue finishes so speaker audio stays out of the command.
export async function playWakeAck() {
  const phrase = WAKE_ACKS[Math.floor(Math.random() * WAKE_ACKS.length)]
  const seq = promptSeq
  if (await playCached(phrase)) return true
  if (seq !== promptSeq) return true
  prefetchWakeAck()
  return playSynthesis(phrase)
}
