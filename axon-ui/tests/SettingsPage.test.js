import { flushPromises, mount } from '@vue/test-utils'
import { expect, it, vi } from 'vitest'
import SettingsPage from '../src/pages/SettingsPage.vue'
import { headerSearchFor } from '../src/lib/headerSearch.js'
import { put } from '../src/lib/api.js'

vi.mock('../src/lib/api.js', () => ({
  get: vi.fn(async path => path === '/settings' ? {
    settings: [
      { category: 'agent', key: 'agent.name', value_type: 'string', value: 'Axon' },
      { category: 'custom', key: 'custom.name', value_type: 'string', value: 'Example' },
    ],
  } : {}),
  post: vi.fn(async () => ({})),
  put: vi.fn(async () => ({ ok: true })),
}))
vi.mock('../src/lib/ttsLocal.js', async importOriginal => ({
  ...await importOriginal(),
  localNetworkPermission: async () => 'prompt',
}))

it('keeps section navigation, search results and unsaved fields in sync', async () => {
  const page = mount(SettingsPage)
  try {
    await flushPromises()
    expect(page.get('[aria-current="page"]').text()).toBe('Agent')
    await page.get('.set-row input').setValue('Draft')

    const picker = page.get('.set-section-picker select')
    expect(picker.get('optgroup[label="Other settings"] option').text()).toBe('Custom')
    await picker.setValue('router:test')
    expect(page.get('.set-test-input').exists()).toBe(true)

    headerSearchFor('settings').value.query = 'name'
    await flushPromises()
    expect(page.findAll('.set-panel')).toHaveLength(2)
    expect(page.find('[aria-current]').exists()).toBe(false)
    expect(picker.element.value).toBe('')

    await page.findAll('.set-rail-btn').find(button => button.text() === 'Agent').trigger('click')
    expect(picker.element.value).toBe('category:agent')
    expect(page.get('.set-row input').element.value).toBe('Draft')
    await page.get('.btn-save').trigger('click')
    expect(put).toHaveBeenCalledWith('/settings/agent.name', { value: 'Draft' })
  } finally {
    page.unmount()
  }
})
