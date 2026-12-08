async function api(method, path, body, signal) {
  const masterKey = localStorage.getItem('AXON_MASTER_KEY')
  // FormData bodies must let fetch set the multipart boundary itself — a
  // manual Content-Type would produce an unparseable request.
  const isForm = typeof FormData !== 'undefined' && body instanceof FormData
  const headers = isForm ? {} : { 'Content-Type': 'application/json' }
  if (masterKey) headers['Authorization'] = `Bearer ${masterKey}`

  const opts = { method, headers, signal }
  if (body !== undefined) opts.body = isForm ? body : JSON.stringify(body)

  const r = await fetch('/api' + path, opts)

  if (r.status === 401) {
    localStorage.removeItem('AXON_MASTER_KEY')
    window.location.reload()
    throw new Error('Unauthorized')
  }

  const text = await r.text()
  let data = null
  if (text) {
    try {
      data = JSON.parse(text)
    } catch {
      data = null
    }
  }

  if (!r.ok) {
    // JSON error bodies keep the { ok:false, error } contract callers rely on.
    if (data && typeof data === 'object') return data
    throw new Error(`Request failed (${r.status} ${r.statusText})`)
  }

  return data ?? {}
}

export const get = (path) => api('GET', path)
export const post = (path, body) => api('POST', path, body)
export const postForm = (path, formData, signal) => api('POST', path, formData, signal)
export const put = (path, body) => api('PUT', path, body)
// `body` is optional — DELETE endpoints that scope the delete (e.g. clearing
// one notification vs. all) read it; the rest call this with the path alone.
export const del = (path, body) => api('DELETE', path, body)

// Binary GET for <a>/<img> targets that cannot set headers (downloads, chat
// images). Takes a full same-origin path like '/api/download?path=…' — the
// master key travels in the Authorization header, never in the URL.
export async function getBlob(path) {
  const masterKey = localStorage.getItem('AXON_MASTER_KEY')
  const headers = {}
  if (masterKey) headers['Authorization'] = `Bearer ${masterKey}`
  const r = await fetch(path, { headers })
  if (r.status === 401) {
    localStorage.removeItem('AXON_MASTER_KEY')
    window.location.reload()
    throw new Error('Unauthorized')
  }
  if (!r.ok) throw new Error(`Request failed (${r.status} ${r.statusText})`)
  return r.blob()
}

// For endpoints whose success body is not JSON (e.g. /audio/speech streams
// audio bytes): same auth handling, but the caller gets the raw Response and
// decides what to do with the body.
export async function postRaw(path, body, signal) {
  const masterKey = localStorage.getItem('AXON_MASTER_KEY')
  const headers = { 'Content-Type': 'application/json' }
  if (masterKey) headers['Authorization'] = `Bearer ${masterKey}`
  const r = await fetch('/api' + path, { method: 'POST', headers, body: JSON.stringify(body), signal })
  if (r.status === 401) {
    localStorage.removeItem('AXON_MASTER_KEY')
    window.location.reload()
    throw new Error('Unauthorized')
  }
  return r
}
