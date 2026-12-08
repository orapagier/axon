import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { createWakeWord, WakeEnrollmentRequired } from '../src/lib/wakeword.js'
import { openMicrophone } from '../src/lib/microphone.js'

vi.mock('rustpotter-worklet', () => ({ ScoreMode: { max: 0 } }))

const getUserMedia = vi.fn()
const stopTrack = vi.fn()
const closeContext = vi.fn()
const onState = vi.fn()

beforeEach(() => {
  vi.stubGlobal('navigator', { mediaDevices: { getUserMedia } })
  getUserMedia.mockResolvedValue({ getTracks: () => [{ stop: stopTrack }] })
  vi.stubGlobal('AudioContext', class {
    sampleRate = 48000
    close = closeContext.mockResolvedValue()
  })
  vi.stubGlobal('fetch', vi.fn(async () => new Response(new Uint8Array([1]))))
})

afterEach(() => {
  vi.unstubAllGlobals()
  vi.useRealTimers()
  vi.resetAllMocks()
})

it.each([
  ['NotAllowedError', /allow microphone access/i],
  ['NotReadableError', /could not start/i],
  ['NotFoundError', /no microphone/i],
])('reports the actual microphone failure for %s', async (name, message) => {
  getUserMedia.mockRejectedValue(new DOMException('capture failed', name))
  await expect(openMicrophone()).rejects.toThrow(message)
})

it('opens enrollment only for a missing model and keeps the microphone closed', async () => {
  fetch.mockResolvedValueOnce(new Response(null, { status: 404 }))
  const listener = createWakeWord({ onState })
  await expect(listener.start()).rejects.toBeInstanceOf(WakeEnrollmentRequired)
  expect(getUserMedia).not.toHaveBeenCalled()
  expect(closeContext).toHaveBeenCalledOnce()
})

it('reports a model authorization failure without asking to enroll again', async () => {
  fetch.mockResolvedValueOnce(new Response(null, { status: 401 }))
  const listener = createWakeWord({ onState })
  await expect(listener.start()).rejects.toThrow(/HTTP 401/)
  expect(getUserMedia).not.toHaveBeenCalled()
})

it('releases a late microphone grant when startup was cancelled', async () => {
  let grant
  getUserMedia.mockImplementation(() => new Promise(resolve => { grant = resolve }))
  const listener = createWakeWord({ onState })
  const pending = listener.start()
  await vi.waitFor(() => expect(getUserMedia).toHaveBeenCalledOnce())
  listener.stop()
  grant({ getTracks: () => [{ stop: stopTrack }] })
  await pending
  expect(stopTrack).toHaveBeenCalledOnce()
  expect(listener.running).toBe(false)
})

it('releases the microphone if the detector worker never starts', async () => {
  vi.useFakeTimers()
  const terminate = vi.fn()
  vi.stubGlobal('Worker', class extends EventTarget {
    postMessage() {}
    terminate = terminate
  })
  const listener = createWakeWord({ onState })
  const failure = expect(listener.start()).rejects.toThrow(/timed out/)
  await vi.runAllTimersAsync()
  await failure
  expect(terminate).toHaveBeenCalledOnce()
  expect(stopTrack).toHaveBeenCalledOnce()
})

it('rejects silent enrollment and encodes a padded phrase at the model sample rate', async () => {
  const { encodeWakeTake } = await import('../src/lib/wakeEnrollment.js')
  const samples = new Float32Array(48000)
  expect(encodeWakeTake(samples, 48000)).toBeNull()
  samples.fill(0.04, 19200, 28800) // 200 ms of speech between two 400 ms pauses
  const blob = encodeWakeTake(samples, 48000)
  const header = new DataView(await blob.arrayBuffer())
  expect(header.getUint32(24, true)).toBe(16000)
  expect(header.getUint32(40, true)).toBe(16000) // 500 ms of mono PCM16
})
