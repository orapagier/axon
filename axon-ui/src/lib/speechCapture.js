// Sample close enough together to hear short syllables between UI ticks.
// Several voiced frames within a syllable qualify even across a brief pause.
import { readLevel } from './audioLevel.js'

export function watchSpeech(analyser, onDone, {
  speechRms = 0.008, noSpeechTicks = 50, cueMs = 0, maxMs = 60000, onSpeechStart,
} = {}) {
  const frameMs = 25
  const onset = []
  const start = performance.now()
  let lastSpeech = null
  const timer = setInterval(() => {
    const now = performance.now()
    const elapsed = now - start
    if (elapsed <= cueMs) return
    if (readLevel(analyser) > speechRms) {
      onset.push(now)
      while (onset[0] < now - 225) onset.shift()
      if (lastSpeech === null && onset.length >= 5) onSpeechStart?.(onset[0])
      if (lastSpeech !== null || onset.length >= 5) lastSpeech = now
    }
    const done = lastSpeech === null ? elapsed >= noSpeechTicks * 100 + cueMs : now - lastSpeech >= 1400
    if (done || elapsed >= maxMs) {
      clearInterval(timer)
      onDone(lastSpeech !== null)
    }
  }, frameMs)
  return () => clearInterval(timer)
}
