// Browser-side TTS engine worker: synthesizes speech on THIS device with the
// sherpa-onnx WebAssembly engine instead of the server (offloading the small
// VPS — see src/lib/ttsBrowser.js for the main-thread side).
//
// Voice bundles are built by deploy/build-browser-tts.sh (GitHub Actions, one
// emscripten package per voice) and served from static/sherpa-tts/<voice>/:
//   sherpa-onnx-wasm-main-tts.js/.wasm/.data   engine + that voice baked in
//   config.json                                { type: vits|kitten, speakers }
// with the engine's config marshalling shared at static/sherpa-tts/sherpa-onnx-tts.js.
// Files are plain static assets, so the browser HTTP-caches them after the
// first download and later loads are revalidations only.
let voice = ''
let cfg = null
let tts = null

const BASE = '/sherpa-tts/'

function modelConfig(type) {
  // Paths are relative to the emscripten virtual FS root, where the voice
  // bundle's files were preloaded at build time (assets@.).
  if (type === 'kitten') {
    return {
      offlineTtsKittenModelConfig: {
        model: './model.onnx',
        voices: './voices.bin',
        tokens: './tokens.txt',
        dataDir: './espeak-ng-data',
      },
    }
  }
  return {
    offlineTtsVitsModelConfig: {
      model: './model.onnx',
      tokens: './tokens.txt',
      dataDir: './espeak-ng-data',
    },
  }
}

self.Module = {
  locateFile: (path) => BASE + voice + '/' + path,
  onRuntimeInitialized: () => {
    try {
      tts = createOfflineTts(self.Module, {
        offlineTtsModelConfig: {
          ...modelConfig(cfg.type),
          numThreads: 1,
          debug: 0,
          provider: 'cpu',
        },
        maxNumSentences: 1,
      })
      self.postMessage({
        type: 'ready',
        sampleRate: tts.sampleRate,
        speakers: tts.numSpeakers,
      })
    } catch (err) {
      self.postMessage({ type: 'error', message: 'TTS init failed: ' + (err?.message || err) })
    }
  },
}

// 16-bit mono PCM WAV — the same container shape the /audio/speech fallback
// produces, so callers treat both identically.
function encodeWav(samples, sampleRate) {
  const buf = new ArrayBuffer(44 + samples.length * 2)
  const v = new DataView(buf)
  const tag = (o, s) => {
    for (let i = 0; i < s.length; i++) v.setUint8(o + i, s.charCodeAt(i))
  }
  tag(0, 'RIFF')
  v.setUint32(4, 36 + samples.length * 2, true)
  tag(8, 'WAVE')
  tag(12, 'fmt ')
  v.setUint32(16, 16, true)
  v.setUint16(20, 1, true)
  v.setUint16(22, 1, true)
  v.setUint32(24, sampleRate, true)
  v.setUint32(28, sampleRate * 2, true)
  v.setUint16(32, 2, true)
  v.setUint16(34, 16, true)
  tag(36, 'data')
  v.setUint32(40, samples.length * 2, true)
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]))
    v.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true)
  }
  return buf
}

self.onmessage = async ({ data }) => {
  if (data.type === 'init') {
    try {
      voice = data.voice
      const r = await fetch(BASE + voice + '/config.json')
      if (!r.ok) throw new Error('voice bundle not found (HTTP ' + r.status + ')')
      cfg = await r.json()
      importScripts(BASE + 'sherpa-onnx-tts.js')
      importScripts(BASE + voice + '/sherpa-onnx-wasm-main-tts.js')
      // The .data download + runtime init continue async; onRuntimeInitialized
      // posts 'ready' (or 'error') when the engine can generate.
    } catch (err) {
      self.postMessage({ type: 'error', message: err?.message || String(err) })
    }
  } else if (data.type === 'generate' && tts) {
    try {
      const audio = tts.generate({
        text: data.text,
        sid: data.sid || 0,
        speed: data.speed || 1.0,
      })
      const wav = encodeWav(audio.samples, audio.sampleRate)
      self.postMessage({ type: 'result', id: data.id, wav }, [wav])
    } catch (err) {
      self.postMessage({
        type: 'error',
        id: data.id,
        message: 'generation failed: ' + (err?.message || err),
      })
    }
  } else if (data.type === 'generate') {
    self.postMessage({ type: 'error', id: data.id, message: 'engine not ready' })
  }
}
