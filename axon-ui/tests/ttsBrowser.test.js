import { describe, it, expect, beforeEach, vi, afterEach } from 'vitest'
import {
  browserVoiceId,
  setBrowserVoice,
  browserVoiceEnabled,
  synthBlob,
  listBrowserVoices,
} from '../src/lib/ttsBrowser.js'

// ttsBrowser is the browser-voice entry point every speech path gates on.
// These tests cover the contract the callers rely on: the per-device
// selection persists locally, and synthBlob resolves null — never throws —
// whenever the browser voice is off, so the server ladder stays in charge.
describe('ttsBrowser', () => {
  beforeEach(() => localStorage.clear())
  afterEach(() => vi.unstubAllGlobals())

  it('persists the selected voice per device and clears it with an empty id', () => {
    setBrowserVoice('vits-piper-en_US-ryan-medium')
    expect(browserVoiceId()).toBe('vits-piper-en_US-ryan-medium')
    expect(browserVoiceEnabled()).toBe(true)
    setBrowserVoice('')
    expect(browserVoiceId()).toBe('')
    expect(browserVoiceEnabled()).toBe(false)
  })

  it('synthBlob is a null no-op when no browser voice is selected', async () => {
    // Off by default in the test env — no worker may be spawned at all.
    expect(await synthBlob('hello')).toBeNull()
  })

  it('synthBlob stays null when the fetch signal is already aborted', async () => {
    setBrowserVoice('vits-piper-en_US-ryan-medium')
    const signal = AbortSignal.abort()
    expect(await synthBlob('hello', { signal })).toBeNull()
  })

  it('listBrowserVoices is empty when nothing is deployed', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: false, status: 404 })))
    expect(await listBrowserVoices()).toEqual([])
  })
})
