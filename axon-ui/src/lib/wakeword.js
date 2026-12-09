// On-device wake word detection ("Hey Axon") via rustpotter-worklet (WASM).
// Unlike the removed Web Speech implementation, everything runs locally: the
// mic stream stays open (steady OS indicator, no per-session chimes) and audio
// never leaves the machine. The runtime assets and the personal .rpw model are
// served from /rustpotter/ (copies of rustpotter-worklet@3.0.3 dist files —
// re-copy them if the npm package is ever upgraded).
import { ScoreMode } from 'rustpotter-worklet'
import { readLevel } from './audioLevel.js'
import { openMicrophone } from './microphone.js'

const ASSETS = {
  workletPath: '/rustpotter/rustpotter-worklet.min.js',
  workerPath: '/rustpotter/rustpotter-worker.min.js',
  wasmPath: '/rustpotter/rustpotter_wasm_bg.wasm',
}
// The personal model built via EnrollWakeWord.vue (served from
// /api/wakeword/model, auth-gated like the rest of /api/*). There is no
// shared/default fallback model. A missing model opens enrollment in Chat.
const PERSONAL_MODEL_URL = '/api/wakeword/model'
const MODEL_KEY = 'hey axon'

export class WakeEnrollmentRequired extends Error {}

async function loadWakeModel(signal) {
  const masterKey = localStorage.getItem('AXON_MASTER_KEY')
  const headers = masterKey ? { Authorization: `Bearer ${masterKey}` } : {}
  const response = await fetch(PERSONAL_MODEL_URL, { headers, signal, cache: 'no-store' })
  if (response.status === 404) throw new WakeEnrollmentRequired('Record your wake phrase for this Axon instance.')
  if (!response.ok) throw new Error(`Could not load the wake phrase from this instance (HTTP ${response.status}).`)
  return response.arrayBuffer()
}

// The packaged client waits indefinitely when the worker script or WASM fails
// to load. Use the bundled worker protocol so a failed startup releases the mic.
function workerCommand(worker, command, payload, reply, signal, transfer = []) {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted()
    const timeout = setTimeout(() => finish(reject, new Error('The wake word detector timed out during startup. Try again.')), 15000)
    function finish(callback, value) {
      clearTimeout(timeout)
      worker.removeEventListener('message', onMessage)
      worker.removeEventListener('error', onError)
      signal.removeEventListener('abort', onAbort)
      callback(value)
    }
    function onMessage({ data }) {
      if (data[0] === reply) finish(resolve, data[1])
    }
    function onError() { finish(reject, new Error('Could not load the wake word worker for this site.')) }
    function onAbort() { finish(reject, signal.reason) }
    worker.addEventListener('message', onMessage)
    worker.addEventListener('error', onError)
    signal.addEventListener('abort', onAbort)
    try {
      worker.postMessage([command, payload], transfer)
    } catch (err) {
      finish(reject, err)
    }
  })
}

// Mirrors the CLI flags that passed the live mic test (spot -g -e -t 0.47):
// eager detection at 10 partial scores, gain normalization on, band-pass off.
const DETECTOR_CONFIG = {
  threshold: 0.47,
  averagedThreshold: 0,
  scoreRef: 0.22,
  bandSize: 5,
  minScores: 10,
  eager: true,
  scoreMode: ScoreMode.max,
  vadMode: undefined,
  gainNormalizerEnabled: true,
  minGain: 0.1,
  maxGain: 1.0,
  bandPassEnabled: false,
  bandPassLowCutoff: 80,
  bandPassHighCutoff: 400,
}

export const FOLLOWUP_CAPTURE = { speechRms: 0.025, noSpeechTicks: 50 }

export const wakeWordSupported =
  typeof navigator !== 'undefined' &&
  !!navigator.mediaDevices?.getUserMedia &&
  typeof AudioWorkletNode !== 'undefined' &&
  typeof WebAssembly !== 'undefined'

export function createWakeWord({ onDetection, onState, onError }) {
  let ctx = null
  let worker = null
  const controller = new AbortController()
  let stream = null
  let source = null
  let node = null
  let analyser = null
  // The lower fifth of the past four seconds estimates the room noise even
  // when the last few samples contain the wake phrase itself.
  const recentLevels = []
  let levelTimer = null
  let running = false
  let thinkingTimer = null
  let thinkingAlt = false

  function ensureCtx() {
    if (!ctx) {
      const Ctx = window.AudioContext || window.webkitAudioContext
      ctx = new Ctx()
    }
    if (ctx.state === 'suspended') ctx.resume().catch(() => {})
    return ctx
  }

  async function start() {
    if (running) return
    try {
      ensureCtx()
      const { signal } = controller
      const model = await loadWakeModel(signal)
      signal.throwIfAborted()
      const input = await openMicrophone({ echoCancellation: true, noiseSuppression: true, autoGainControl: true })
      if (signal.aborted) {
        input.getTracks().forEach(track => track.stop())
        return
      }
      stream = input
      const wasm = await fetch(ASSETS.wasmPath, { signal })
      if (!wasm.ok) throw new Error(`Could not load the wake word detector (HTTP ${wasm.status}).`)
      const wasmBytes = await wasm.arrayBuffer()
      signal.throwIfAborted()
      worker = new Worker(ASSETS.workerPath)
      const ready = await workerCommand(worker, 'start', { sampleRate: ctx.sampleRate, wasmBytes, config: DETECTOR_CONFIG }, 'started', signal, [wasmBytes])
      if (!ready) throw new Error('The browser could not initialize the WebAssembly wake word detector.')
      const added = await workerCommand(worker, 'add_wakeword', [MODEL_KEY, model], 'wakeword_added', signal, [model])
      if (!added) throw new WakeEnrollmentRequired('The saved wake phrase could not be read. Record it again.')
      await ctx.audioWorklet.addModule(ASSETS.workletPath)
      signal.throwIfAborted()
      node = new AudioWorkletNode(ctx, 'rustpotter-worklet', { numberOfOutputs: 0 })
      const connected = await workerCommand(worker, 'start_port', node.port, 'port_started', signal, [node.port])
      signal.throwIfAborted()
      if (!connected) throw new Error('Could not connect the microphone audio processor to the wake word detector.')
      worker.addEventListener('message', ({ data }) => {
        if (running && data[0] === 'detection') onDetection(data[1])
      })
      source = ctx.createMediaStreamSource(stream)
      analyser = ctx.createAnalyser()
      analyser.fftSize = 1024
      source.connect(analyser)
      // The processor node is created with numberOfOutputs: 0, so it must not
      // be connected onward (connect() throws IndexSizeError on a 0-output
      // node); feeding it input is enough to keep the worklet processing.
      source.connect(node)
      if (ctx.state === 'suspended') throw new Error('Tap the wake word button again to activate microphone audio in this tab.')
      const track = stream.getAudioTracks()[0]
      if (!track || track.readyState === 'ended') throw new Error('The microphone disconnected during startup.')
      function interrupted() {
        if (!running) return
        stop()
        onError?.('Wake word listening stopped. Check the microphone and turn the wake word on again.')
      }
      track.addEventListener('ended', interrupted, { signal })
      node.addEventListener('processorerror', interrupted, { signal })
      worker.addEventListener('error', interrupted, { signal })
      levelTimer = setInterval(() => {
        recentLevels.push(readLevel(analyser))
        if (recentLevels.length > 32) recentLevels.shift()
      }, 125)
      running = true
      onState('listening')
    } catch (err) {
      if (controller.signal.aborted) return
      teardown()
      throw err
    }
  }

  function teardown() {
    clearInterval(levelTimer)
    controller.abort()
    running = false
    try {
      source?.disconnect()
    } catch {
      // already disconnected
    }
    try {
      node?.disconnect()
    } catch {
      // already disconnected
    }
    worker?.terminate()
    stream?.getTracks().forEach(track => track.stop())
    ctx?.close().catch(() => {})
    ctx = worker = stream = source = node = analyser = null
  }

  function stop() {
    stopThinking()
    teardown()
    onState('off')
  }

  // A soft, sparse "still here" shimmer for the THINKING phase, so a hands-free
  // user knows the agent is working and not dead during the silent think +
  // first-synth gap. A quiet two-note tingle (E6/G6) every ~1.3s, well under the
  // wake chime's level so it never competes with speech. Reuses the same
  // unlocked AudioContext as chime().
  function thinkTick() {
    try {
      const c = ensureCtx()
      const t = c.currentTime
      const osc = c.createOscillator()
      const gain = c.createGain()
      osc.type = 'sine'
      osc.frequency.setValueAtTime(thinkingAlt ? 1568 : 1319, t)
      thinkingAlt = !thinkingAlt
      const peak = 0.04
      const dur = 0.16
      gain.gain.setValueAtTime(0.0001, t)
      gain.gain.exponentialRampToValueAtTime(peak, t + 0.015)
      gain.gain.exponentialRampToValueAtTime(0.0001, t + dur)
      osc.connect(gain)
      gain.connect(c.destination)
      osc.start(t)
      osc.stop(t + dur + 0.02)
    } catch {
      // no audio — the orb's THINKING animation still conveys state
    }
  }

  function startThinking() {
    if (thinkingTimer) return
    thinkTick() // first tick now, so the gap right after the label isn't silent
    thinkingTimer = setInterval(thinkTick, 1300)
  }

  function stopThinking() {
    clearInterval(thinkingTimer)
    thinkingTimer = null
  }

  // A short ready tone leaves room for speech immediately after detection.
  function chime(soft = false) {
    try {
      const c = ensureCtx()
      const t = c.currentTime
      const osc = c.createOscillator()
      const gain = c.createGain()
      osc.frequency.value = soft ? 880 : 660
      gain.gain.setValueAtTime(0.0001, t)
      gain.gain.exponentialRampToValueAtTime(soft ? 0.04 : 0.06, t + 0.01)
      gain.gain.exponentialRampToValueAtTime(0.0001, t + 0.055)
      osc.connect(gain)
      gain.connect(c.destination)
      osc.start(t)
      osc.stop(t + 0.06)
    } catch {
      // no audio — the button state change is still visible
    }
  }

  return {
    start,
    stop,
    chime,
    startThinking,
    stopThinking,
    get speechRms() {
      if (recentLevels.length < 8) return 0.008
      const sorted = [...recentLevels].sort((a, b) => a - b)
      return Math.max(0.003, sorted[Math.floor(sorted.length / 5)] * 1.8)
    },
    get stream() {
      return stream
    },
    get running() {
      return running
    },
    // Live AnalyserNode on the wake mic stream — the same one watchSilence
    // reads for RMS, exposed so the hands-free voice orb (VoiceOrb.vue) can
    // drive its animation off real mic level instead of a synthetic pulse.
    get analyser() {
      return analyser
    },
  }
}
