import { describe, it, expect, vi, afterEach } from 'vitest'
import {
  probeLocal,
  resetLocalTts,
  synthLocal,
  setLocalTtsVoice,
  setLocalTtsSid,
  setLocalTtsSpeed,
  setLocalTtsEnabled,
  installLocalVoice,
} from '../src/lib/ttsLocal.js'

afterEach(() => {
  vi.unstubAllGlobals()
  localStorage.clear()
  resetLocalTts()
})

describe('local TTS', () => {
  it('speaks through the loopback service when it is up', async () => {
    const fetch = vi.fn(async (url) =>
      String(url).endsWith('/health')
        ? new Response('{}', { status: 200 })
        : new Response(new Blob([new Uint8Array([1, 2, 3])]), { status: 200 }),
    )
    vi.stubGlobal('fetch', fetch)

    const blob = await synthLocal('Hello.')
    expect(blob).toBeInstanceOf(Blob)
    expect(fetch.mock.calls.map(([url]) => url)).toEqual([
      'http://127.0.0.1:8765/health',
      'http://127.0.0.1:8765/speak',
    ])
  })

  it('returns null instead of throwing when the service is absent', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => {
      throw new TypeError('connection refused')
    }))

    expect(await probeLocal()).toBe(false)
    expect(await synthLocal('Hello.')).toBeNull()
  })

  it('sends the selected voice, speaker and speed', async () => {
    const fetch = vi.fn(async (url) =>
      String(url).endsWith('/health')
        ? new Response('{}', { status: 200 })
        : new Response(new Blob([new Uint8Array([1])]), { status: 200 }),
    )
    vi.stubGlobal('fetch', fetch)
    setLocalTtsVoice('en_US-amy-medium')
    setLocalTtsSid(2)
    setLocalTtsSpeed(1.1)

    await synthLocal('Hi.')

    const body = JSON.parse(fetch.mock.calls[1][1].body)
    expect(body).toEqual({
      text: 'Hi.',
      voice: 'en_US-amy-medium',
      sid: 2,
      speed: 1.1,
    })
  })

  it('never touches the loopback service when the device switch is off', async () => {
    const fetch = vi.fn()
    vi.stubGlobal('fetch', fetch)
    setLocalTtsEnabled(false)

    expect(await probeLocal()).toBe(false)
    expect(await synthLocal('Hello.')).toBeNull()
    expect(fetch).not.toHaveBeenCalled()
  })

  it('installs a voice through the local service', async () => {
    const fetch = vi.fn(async (url) =>
      new Response(JSON.stringify({ ok: true, voice: String(url).split('/').pop() }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    )
    vi.stubGlobal('fetch', fetch)

    const r = await installLocalVoice('en_US-amy-medium')
    expect(r.ok).toBe(true)
    expect(fetch.mock.calls[0][0]).toBe('http://127.0.0.1:8765/voices/install')
    expect(JSON.parse(fetch.mock.calls[0][1].body)).toEqual({ voice: 'en_US-amy-medium' })
  })
})
