import { postRaw } from './api.js'
import { synthLocal } from './ttsLocal.js'

// A distinctive phrase keeps short user answers such as "yes" unambiguous.
const WAKE_ACK = "I'm listening."

let cachedUrl = null
let prefetch = null

// Strip the known phrase only from a recording with possible speaker bleed.
// Keep the original spelling and punctuation of the rest of the command.
export function withoutWakeAck(text) {
  // An interruption can leave just the beginning or end of the cue.
  if (/^\s*(?:i['’]?m|i am|listening)[.!?…]*\s*$/iu.test(text)) return ''
  // Require a phrase boundary so that "I'm listening to music" stays intact.
  return text.replace(/^\s*(?:i['’]?m|i am)\s+listening(?:\s*$|\s*[.,!?:;…—–-]+\s*)/iu, '').trim()
}

async function fetchWakeAck() {
  let blob = await synthLocal(WAKE_ACK)
  if (!blob) {
    const res = await postRaw('/audio/speech', { text: WAKE_ACK })
    if (!res.ok || !res.headers.get('content-type')?.startsWith('audio/')) return
    blob = await res.blob()
  }
  if (blob.size) cachedUrl = URL.createObjectURL(blob)
}

// The wake listener warms the configured voice once. Retry a failed fetch
// on the next wake while the browser voice covers this one.
export function prefetchWakeAck() {
  if (!cachedUrl && !prefetch) {
    prefetch = fetchWakeAck().catch(() => {}).finally(() => { prefetch = null })
  }
  return prefetch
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

function playCached(onPlaying) {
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
      stop() {
        try {
          el.pause()
        } catch {
          // element already torn down — nothing to silence
        }
        done(true)
      },
    }
    // The watchdog resolves even if the element never fires ended/error
    // and actually stops playback if the completion event never arrives.
    watchdog = setTimeout(() => handle.stop(), 2500)
    el.onplaying = onPlaying
    el.onended = () => done(true)
    el.onerror = () => done(false)
    activePrompt = handle
    el.play().catch(() => done(false)) // autoplay blocked before any gesture
  })
}

function playSynthesis(onPlaying) {
  if (typeof window === 'undefined' || (!window.speechSynthesis || typeof SpeechSynthesisUtterance === 'undefined')) {
    return Promise.resolve(false)
  }
  return new Promise((resolve) => {
    const synth = window.speechSynthesis
    const u = new SpeechSynthesisUtterance(WAKE_ACK)
    let watchdog = null
    const finish = (ok) => {
      clearTimeout(watchdog)
      u.onstart = u.onend = u.onerror = null
      if (activePrompt === handle) activePrompt = null
      resolve(ok)
    }
    const handle = {
      stop() {
        finish(true)
        synth.cancel()
      },
    }
    watchdog = setTimeout(() => handle.stop(), 2500)
    u.onstart = onPlaying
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

// Recording is already running. Use an available voice immediately and let
// prefetch finish in the background for the next wake.
export async function playWakeAck(onPlaying) {
  const seq = promptSeq
  if (await playCached(onPlaying)) return true
  if (seq !== promptSeq) return true
  prefetchWakeAck()
  return playSynthesis(onPlaying)
}
