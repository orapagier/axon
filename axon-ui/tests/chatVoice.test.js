import { mount, flushPromises } from '@vue/test-utils'
import { nextTick, ref } from 'vue'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import ChatPage from '../src/pages/ChatPage.vue'
import { postForm } from '../src/lib/api.js'
import { createWakeWord } from '../src/lib/wakeword.js'
import { playWakeAck, stopPrompt } from '../src/lib/voiceprompts.js'
import { subscribe, wsSend } from '../src/lib/ws.js'

vi.mock('../src/lib/voiceprompts.js', async importOriginal => ({
  ...await importOriginal(),
  playWakeAck: vi.fn(), prefetchWakeAck: vi.fn(), stopPrompt: vi.fn(),
}))
vi.mock('../src/lib/ttsLocal.js', () => ({ probeLocal: vi.fn(), synthLocal: vi.fn() }))
vi.mock('../src/lib/api.js', () => ({ get: async () => ({}), postForm: vi.fn(), put: vi.fn(), del: vi.fn(), postRaw: vi.fn() }))
vi.mock('../src/lib/ws.js', () => ({ subscribe: vi.fn(), wsSend: vi.fn(), wsStatus: ref('connected') }))
vi.mock('../src/lib/wakeword.js', () => ({
  wakeWordSupported: true, createWakeWord: vi.fn(), FOLLOWUP_CAPTURE: { speechRms: 0.025, noSpeechTicks: 50 },
  WakeEnrollmentRequired: class extends Error {},
}))

let wrapper, detect, listener, level, stream, stopTrack
const recordings = []
const micButton = () => wrapper.get('button[title^="Dictate"], button[title^="Stop and transcribe"]')
const analyser = { fftSize: 1024, getFloatTimeDomainData: data => data.fill(level) }
class Recorder {
  static isTypeSupported() { return true }
  constructor(input) { this.stream = input }
  start() { recordings.push(this); this.state = 'recording' }
  stop() {
    this.state = 'inactive'
    queueMicrotask(() => {
      // A short valid clip can be smaller than a kilobyte.
      this.ondataavailable({ data: new Blob(['audio'], { type: 'audio/webm' }) })
      this.onstop()
    })
  }
}

beforeEach(async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'performance'] })
  vi.clearAllMocks()
  localStorage.clear()
  recordings.length = 0
  level = 0
  playWakeAck.mockImplementation(started => { started(); return Promise.resolve(true) })
  stopTrack = vi.fn()
  stream = { getTracks: () => [{ stop: stopTrack }] }
  vi.stubGlobal('MediaRecorder', Recorder)
  vi.stubGlobal('navigator', { mediaDevices: { getUserMedia: vi.fn().mockResolvedValue(stream) } })
  vi.stubGlobal('AudioContext', class {
    resume = async () => {}
    close = async () => {}
    createAnalyser = () => analyser
    createMediaStreamSource = () => ({ connect() {} })
  })
  createWakeWord.mockImplementation(({ onDetection, onState }) => {
    detect = onDetection
    listener = {
      running: false, stream, analyser, chime: vi.fn(), startThinking() {}, stopThinking() {},
      start() { this.running = true; onState('listening') },
      stop() { this.running = false; onState('off') },
    }
    return listener
  })
  wsSend.mockReturnValue(true)
  postForm.mockResolvedValue({ text: 'Yes' })
  wrapper = mount(ChatPage, { global: { stubs: { VoiceOrb: true, EnrollWakeWord: true } } })
  await flushPromises()
})

afterEach(() => {
  wrapper.unmount()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

async function enableWake() {
  await wrapper.get('.btn-wake').trigger('click')
  await flushPromises()
}
async function speakThenPause() {
  level = 0.01
  await vi.advanceTimersByTimeAsync(260)
  level = 0
  await vi.advanceTimersByTimeAsync(1500)
  await flushPromises()
}

it('captures immediately on detection, reuses the wake stream and sends a short command once', async () => {
  await enableWake()
  detect()
  expect(recordings[0].stream).toBe(listener.stream)
  expect(playWakeAck).toHaveBeenCalledOnce()
  expect(listener.chime).not.toHaveBeenCalled()
  detect()
  expect(recordings).toHaveLength(1)
  await speakThenPause()
  expect(wsSend).toHaveBeenCalledOnce()
  expect(wsSend).toHaveBeenCalledWith(expect.objectContaining({ task: 'Yes', voice: true }))
  expect(navigator.mediaDevices.getUserMedia).not.toHaveBeenCalled()
  expect(stopTrack).not.toHaveBeenCalled()
})

it('uses the brief ready tone when speech playback is unavailable', async () => {
  playWakeAck.mockResolvedValue(false)
  await enableWake()
  detect()
  await flushPromises()
  expect(listener.chime).toHaveBeenCalledOnce()
  level = 0.09
  await vi.advanceTimersByTimeAsync(75)
  level = 0
  await vi.advanceTimersByTimeAsync(5100)
  expect(postForm).not.toHaveBeenCalled()
  expect(wrapper.find('.handsfree-overlay').exists()).toBe(false)
  expect(listener.running).toBe(true)
})

it.each([false, true])('reveals dictation and streaming replies, with wake enabled = %s', async enabled => {
  if (enabled) await enableWake()
  await wrapper.get('textarea').setValue('my draft')
  postForm.mockResolvedValue({ text: '你好' })
  await micButton().trigger('click')
  await speakThenPause()
  expect(wrapper.emitted('open-chat')).toHaveLength(1)
  expect(wrapper.get('.chat-msg.user').text()).toBe('你好')
  expect(wrapper.get('textarea').element.value).toBe('my draft')
  expect(wrapper.find('.handsfree-overlay').exists()).toBe(false)
  subscribe.mock.calls.at(-1)[0]({ type: 'token', run_id: 'test', text: 'Streaming reply' })
  await nextTick()
  expect(wrapper.get('.chat-msg.agent').text()).toContain('Streaming reply')
  expect(stopTrack).toHaveBeenCalledTimes(enabled ? 0 : 1)
})

it.each(['backdrop', 'Escape'])('dismisses in-flight wake transcription via %s without sending its late response', async via => {
  let resolve
  postForm.mockImplementation(() => new Promise(r => { resolve = r }))
  await enableWake()
  detect()
  await speakThenPause()
  const signal = postForm.mock.calls[0][2]
  if (via === 'backdrop') await wrapper.get('.handsfree-overlay').trigger('click')
  else window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
  expect(signal.aborted).toBe(true)
  resolve({ text: 'late command' })
  await flushPromises()
  expect(wsSend).not.toHaveBeenCalled()
  expect(wrapper.find('.handsfree-overlay').exists()).toBe(false)
})

it('interrupts acknowledgment playback on speech onset, preserving the command in the same recording', async () => {
  postForm.mockResolvedValue({ text: 'I’m listening. Open my chat.' })
  let finish
  playWakeAck.mockImplementation(started => {
    expect(recordings[0].state).toBe('recording')
    started()
    return new Promise(resolve => { finish = resolve })
  })
  await enableWake()
  detect()
  stopPrompt.mockClear()
  level = 0.02
  await vi.advanceTimersByTimeAsync(150)
  expect(stopPrompt).toHaveBeenCalledOnce()
  expect(recordings[0].state).toBe('recording')
  finish(true)
  level = 0
  await vi.advanceTimersByTimeAsync(1500)
  expect(wsSend).toHaveBeenCalledWith(expect.objectContaining({ task: 'Open my chat.' }))
})

it.each(['I am listening!', 'I’m…', 'Listening.'])('discards acknowledgment echo: %s', async text => {
  postForm.mockResolvedValue({ text })
  await enableWake()
  detect()
  await speakThenPause()
  expect(postForm).toHaveBeenCalledOnce()
  expect(wsSend).not.toHaveBeenCalled()
})

it('preserves a user repeating the same words after playback has ended', async () => {
  postForm.mockResolvedValue({ text: "I'm listening." })
  await enableWake()
  detect()
  await vi.advanceTimersByTimeAsync(600)
  await speakThenPause()
  expect(wsSend).toHaveBeenCalledWith(expect.objectContaining({ task: "I'm listening." }))
})

it('keeps the acknowledgment words when they are part of the user’s sentence', async () => {
  postForm.mockResolvedValue({ text: "I'm listening to music." })
  await enableWake()
  detect()
  await speakThenPause()
  expect(wsSend).toHaveBeenCalledWith(expect.objectContaining({ task: "I'm listening to music." }))
})
