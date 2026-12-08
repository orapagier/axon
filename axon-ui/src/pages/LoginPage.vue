<script setup>
import { ref } from 'vue'
import { toast } from '../lib/toast.js'

const masterKey = ref('')
const loading = ref(false)

const emit = defineEmits(['login'])

async function handleLogin() {
  if (!masterKey.value) {
    return toast('Master Key is required', false)
  }

  loading.value = true

  try {
    // Verify key against the API before storing.
    const r = await fetch('/api/settings', {
      headers: { Authorization: `Bearer ${masterKey.value}` },
    })

    if (!r.ok) {
      toast(r.status === 401 ? 'Invalid master key' : 'Could not reach the workspace. Try again.', false)
      return
    }

    localStorage.setItem('AXON_MASTER_KEY', masterKey.value)
    emit('login')
  } catch (e) {
    toast('Connection error', false)
  } finally {
    loading.value = false
  }
}
</script>

<template>
  <main class="login-page">
    <div class="login-spread">
      <div class="login-art">
        <div class="login-brand">
          <img
            src="/favicon.png"
            width="36"
            height="36"
            alt=""
          >
          <span>Axon</span>
        </div>
      </div>
      <section
        class="login-card"
        aria-labelledby="login-heading"
      >
        <h1 id="login-heading">
          Open your workspace
        </h1>
        <form
          class="login-form"
          @submit.prevent="handleLogin"
        >
          <div class="form-field">
            <label for="master-key">Master access key</label>
            <input
              id="master-key"
              v-model="masterKey"
              type="password"
              placeholder="Enter your master key"
              autocomplete="current-password"
              aria-describedby="master-key-help"
              required
              autofocus
            >
          </div>
          <button
            type="submit"
            class="btn btn-save login-btn"
            :disabled="loading"
          >
            {{ loading ? 'Signing in…' : 'Sign in' }}
          </button>
          <p
            id="master-key-help"
            class="login-help"
          >
            Use the <code>AXON_MASTER_KEY</code> from your agent’s <code>.env</code> file.
          </p>
        </form>
      </section>
    </div>
  </main>
</template>
