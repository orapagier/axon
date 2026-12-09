import { mount, flushPromises } from '@vue/test-utils'
import { nextTick, ref } from 'vue'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import ChatPage from '../src/pages/ChatPage.vue'
import { synthLocal } from '../src/lib/ttsLocal.js'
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
  playWakeAck.mockResolvedValue(true)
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
      running: false, stream, analyser, speechRms: 0.008, chime: vi.fn(), startThinking() {}, stopThinking() {},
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

it('records on the wake stream after playback and sends a short command once', async () => {
  await enableWake()
  detect()
  await flushPromises()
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

it('finishes the acknowledgment before opening the recorder, even with loud speaker bleed', async () => {
  let finish
  playWakeAck.mockImplementation(() => new Promise(resolve => { finish = resolve }))
  await enableWake()
  stopPrompt.mockClear()
  detect()
  detect()
  level = 0.12
  await vi.advanceTimersByTimeAsync(2600)
  expect(wrapper.get('.handsfree-status').text()).toContain('speaking')
  expect(playWakeAck).toHaveBeenCalledOnce()
  expect(stopPrompt).not.toHaveBeenCalled()
  expect(recordings).toHaveLength(0)
  finish(true)
  await flushPromises()
  expect(wrapper.get('.handsfree-status').text()).toContain('Listening')
  expect(recordings).toHaveLength(1)
  await speakThenPause()
  expect(wsSend).toHaveBeenCalledWith(expect.objectContaining({ task: 'Yes' }))
})

it('resumes after a held acknowledgment without saying it again', async () => {
  let finish
  playWakeAck.mockImplementation(() => new Promise(resolve => { finish = resolve }))
  await enableWake()
  detect()
  await nextTick()
  const orb = wrapper.get('.handsfree-orb-tap')
  await orb.trigger('click')
  finish(true)
  await flushPromises()
  expect(recordings).toHaveLength(0)
  await orb.trigger('click')
  expect(playWakeAck).toHaveBeenCalledOnce()
  expect(recordings).toHaveLength(1)
})

it('does not start a late recording after dismissing an acknowledgment', async () => {
  let finish
  playWakeAck.mockImplementation(() => new Promise(resolve => { finish = resolve }))
  await enableWake()
  detect()
  await nextTick()
  await wrapper.get('.handsfree-overlay').trigger('click')
  finish(true)
  await flushPromises()
  expect(recordings).toHaveLength(0)
  expect(wrapper.find('.handsfree-overlay').exists()).toBe(false)
})

it('ends the command when speech falls back to the room noise level', async () => {
  await enableWake()
  listener.speechRms = 0.022
  detect()
  await flushPromises()
  level = 0.05
  await vi.advanceTimersByTimeAsync(300)
  level = 0.012
  await vi.advanceTimersByTimeAsync(1500)
  expect(postForm).toHaveBeenCalledOnce()
  expect(wsSend).toHaveBeenCalledOnce()
})

it('preserves words spoken after the cue, including the acknowledgment itself', async () => {
  postForm.mockResolvedValue({ text: "I'm listening." })
  await enableWake()
  detect()
  await speakThenPause()
  expect(wsSend).toHaveBeenCalledWith(expect.objectContaining({ task: "I'm listening." }))
})

it.each([
  ['Hey Axon', false],
  ['Change the subject', true],
])('checks overlapping speech while the reply keeps playing: %s', async (transcript, interrupts) => {
  const audio = []
  vi.stubGlobal('Audio', class {
    pause = vi.fn()
    play = async () => { this.onplaying?.() }
    constructor() { audio.push(this) }
  })
  synthLocal.mockResolvedValue(new Blob(['reply'], { type: 'audio/wav' }))
  await wrapper.get('.btn-wake-tune').trigger('click')
  const barge = wrapper.get('input[type="checkbox"]')
  await barge.setValue(true)
  await enableWake()
  detect()
  await speakThenPause()
  const event = subscribe.mock.calls.at(-1)[0]
  event({ type: 'token', run_id: 'voice', text: 'Hey Axon. Here is the second sentence.' })
  event({ type: 'done', run_id: 'voice', full_text: 'Hey Axon. Here is the second sentence.' })
  await flushPromises()
  expect(audio).toHaveLength(1)
  postForm.mockResolvedValue({ text: transcript })
  level = 0.1
  await vi.advanceTimersByTimeAsync(450)
  expect(recordings).toHaveLength(2)
  expect(audio[0].pause).not.toHaveBeenCalled()
  detect()
  audio[0].onended()
  await flushPromises()
  expect(audio).toHaveLength(2)
  level = 0
  await vi.advanceTimersByTimeAsync(1500)
  await flushPromises()
  expect(playWakeAck).toHaveBeenCalledOnce()
  if (interrupts) {
    expect(wsSend).toHaveBeenCalledWith(expect.objectContaining({ task: transcript }))
    expect(audio[1].pause).toHaveBeenCalledOnce()
  } else {
    expect(wsSend).toHaveBeenCalledOnce()
    expect(audio[1].pause).not.toHaveBeenCalled()
    audio[1].onended()
    await vi.advanceTimersByTimeAsync(300)
    expect(wrapper.get('.handsfree-status').text()).toContain('Listening')
  }
})

it('ignores a wake owned by another dashboard and releases its own turn on dismissal', async () => {
  let granted = false
  let ownership
  navigator.locks = { request: vi.fn((name, options, claim) => {
    ownership = Promise.resolve(claim(granted ? {} : null))
    return ownership
  }) }
  await enableWake()
  detect()
  expect(playWakeAck).not.toHaveBeenCalled()
  granted = true
  detect()
  await flushPromises()
  expect(playWakeAck).toHaveBeenCalledOnce()
  const released = vi.fn()
  ownership.then(released)
  expect(released).not.toHaveBeenCalled()
  await wrapper.get('.handsfree-overlay').trigger('click')
  await flushPromises()
  expect(released).toHaveBeenCalledOnce()
})
