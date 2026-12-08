<script setup>
import { ref, computed, nextTick, defineAsyncComponent, markRaw, onMounted, onUnmounted, watch } from 'vue'
import { wsStatus, connectWs, subscribe } from './lib/ws.js'
import { loadNotifications, pushWsNotification } from './lib/notifications.js'
import { toast } from './lib/toast.js'
import { confirmDialog } from './lib/confirm.js'
import { headerSearchFor } from './lib/headerSearch.js'
import ConfirmDialog from './components/ConfirmDialog.vue'
import PromptDialog from './components/PromptDialog.vue'
import NotificationBell from './components/NotificationBell.vue'
import ToastHost from './components/ToastHost.vue'
import SearchInput from './components/SearchInput.vue'
import LoginPage from './pages/LoginPage.vue'

const PAGES = {
  chat: markRaw(defineAsyncComponent(() => import('./pages/ChatPage.vue'))),
  models: markRaw(defineAsyncComponent(() => import('./pages/ModelsPage.vue'))),
  tools: markRaw(defineAsyncComponent(() => import('./pages/ToolsPage.vue'))),
  memories: markRaw(defineAsyncComponent(() => import('./pages/MemoriesPage.vue'))),
  tasks: markRaw(defineAsyncComponent(() => import('./pages/TasksPage.vue'))),
  workflows: markRaw(defineAsyncComponent(() => import('./pages/WorkflowsPage.vue'))),
  crm: markRaw(defineAsyncComponent(() => import('./pages/CrmPage.vue'))),
  services: markRaw(defineAsyncComponent(() => import('./pages/ServicesPage.vue'))),
  devices: markRaw(defineAsyncComponent(() => import('./pages/DevicesPage.vue'))),
  files: markRaw(defineAsyncComponent(() => import('./pages/FilesPage.vue'))),
  docs: markRaw(defineAsyncComponent(() => import('./pages/DocsPage.vue'))),
  settings: markRaw(defineAsyncComponent(() => import('./pages/SettingsPage.vue'))),
}

const NAV = [
  {
    id: 'chat',
    label: 'Chat',
    description: 'Agent conversations and runs',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 4h14a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H9l-5 4V6a2 2 0 0 1 2-2Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M8.5 9h7M8.5 12.5h4.5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>',
  },
  {
    id: 'models',
    label: 'Models',
    description: 'Manage providers, routing priorities, and quotas.',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="7" y="7" width="10" height="10" rx="1.5" fill="none" stroke="currentColor" stroke-width="2"/><path d="M10 2.5V6M14 2.5V6M10 18v3.5M14 18v3.5M2.5 10H6M2.5 14H6M18 10h3.5M18 14h3.5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>',
  },
  {
    id: 'tools',
    label: 'Tools',
    description: 'Choose which tools your agent can use.',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  },
  {
    id: 'memories',
    label: 'Memories',
    description: 'Explore recent runs and search long-term memory.',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M9.5 2A2.5 2.5 0 0 1 12 4.5v15a2.5 2.5 0 0 1-4.96.44 2.5 2.5 0 0 1-2.96-3.08 3 3 0 0 1-.34-5.58 2.5 2.5 0 0 1 1.32-4.24 2.5 2.5 0 0 1 1.98-3A2.5 2.5 0 0 1 9.5 2Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round"/><path d="M14.5 2A2.5 2.5 0 0 0 12 4.5v15a2.5 2.5 0 0 0 4.96.44 2.5 2.5 0 0 0 2.96-3.08 3 3 0 0 0 .34-5.58 2.5 2.5 0 0 0-1.32-4.24 2.5 2.5 0 0 0-1.98-3A2.5 2.5 0 0 0 14.5 2Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round"/></svg>',
  },
  {
    id: 'tasks',
    label: 'Tasks',
    description: 'Schedule agent jobs and manage recurring work.',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M8 2v4M16 2v4M4 10h16M6 5h12a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/><path d="m10 14 1.5 1.5L15 12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  },
  {
    id: 'workflows',
    label: 'Workflows',
    description: 'Visual automation canvas',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="6" cy="6" r="2.5" fill="none" stroke="currentColor" stroke-width="2"/><circle cx="18" cy="12" r="2.5" fill="none" stroke="currentColor" stroke-width="2"/><circle cx="6" cy="18" r="2.5" fill="none" stroke="currentColor" stroke-width="2"/><path d="M8.5 7.2 15.5 10.8M8.5 16.8l7-3.6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>',
  },
  {
    id: 'crm',
    label: 'CRM',
    description: 'Leads, deals, and organizations',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M16 21v-2a4 4 0 0 0-4-4H7a4 4 0 0 0-4 4v2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><circle cx="9.5" cy="7.5" r="3.5" fill="none" stroke="currentColor" stroke-width="2"/><path d="M21 21v-2a4 4 0 0 0-3-3.87M15.5 4.13a3.5 3.5 0 0 1 0 6.75" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>',
  },
  {
    id: 'services',
    label: 'Services',
    description: 'Connect accounts and manage integrations.',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M9 2.5V8M15 2.5V8M6 8h12l-1.2 5.5a5 5 0 0 1-9.6 0L6 8Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><path d="M12 17.5v4" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>',
  },
  {
    id: 'devices',
    label: 'Devices',
    description: 'Manage the phones and computers connected to your agent.',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="7" y="2.5" width="10" height="19" rx="2" fill="none" stroke="currentColor" stroke-width="2"/><path d="M11 18.5h2" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>',
  },
  {
    id: 'files',
    label: 'Files',
    description: 'Upload files and download agent outputs.',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4.2a2 2 0 0 1 1.4.6L12.4 7H19a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round"/></svg>',
  },
  {
    id: 'docs',
    label: 'Docs',
    description: 'Searchable product documentation',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 6c-1.8-1.3-4.3-2-8-2v14c3.7 0 6.2.7 8 2 1.8-1.3 4.3-2 8-2V4c-3.7 0-6.2.7-8 2Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round"/><path d="M12 6v14" fill="none" stroke="currentColor" stroke-width="2"/></svg>',
  },
  {
    id: 'settings',
    label: 'Settings',
    description: 'Configure your agent and its runtime.',
    icon: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 8.5A3.5 3.5 0 1 0 12 15.5 3.5 3.5 0 0 0 12 8.5Z" fill="none" stroke="currentColor" stroke-width="2"/><path d="M19.4 15a1 1 0 0 0 .2 1.1l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1 1 0 0 0-1.1-.2 1 1 0 0 0-.6.9V20a2 2 0 1 1-4 0v-.2a1 1 0 0 0-.6-.9 1 1 0 0 0-1.1.2l-.1.1a2 2 0 0 1-2.8-2.8l.1-.1a1 1 0 0 0 .2-1.1 1 1 0 0 0-.9-.6H4a2 2 0 1 1 0-4h.2a1 1 0 0 0 .9-.6 1 1 0 0 0-.2-1.1l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1 1 0 0 0 1.1.2 1 1 0 0 0 .6-.9V4a2 2 0 1 1 4 0v.2a1 1 0 0 0 .6.9 1 1 0 0 0 1.1-.2l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1 1 0 0 0-.2 1.1 1 1 0 0 0 .9.6H20a2 2 0 1 1 0 4h-.2a1 1 0 0 0-.9.6Z" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/></svg>',
  },
]

const activePage = ref('chat')
const chatPage = ref(null)
function setChatPage(instance) {
  chatPage.value = instance
}
// Chat stays mounted once visited so navigating away doesn't wipe the
// conversation. Other pages unmount so their polling timers stop.
const KEEP_MOUNTED = new Set(['chat'])
// Full-bleed pages: they own their own gutters and must reach the sidebar
// hairline, so they skip .page's padding and 1440px centring. Chat needs it so
// its conversation rail sits flush against the shell nav instead of floating in
// the middle of a wide screen; Workflows needs the whole canvas.
const FLUSH_PAGES = new Set(['chat', 'workflows', 'docs', 'settings'])
const visitedPages = ref(new Set(['chat']))
const sidebarOpen = ref(false)
const savedNavWidth = localStorage.getItem('axon.navWidth')
const compactNavigation = ref(savedNavWidth ? savedNavWidth === 'compact' : window.innerWidth < 1100)
const isSidebarCollapsed = computed(() => compactNavigation.value && !sidebarOpen.value)
const desktopNavigation = window.matchMedia('(min-width: 768px)')
function onNavigationResize(event) {
  if (event.matches) sidebarOpen.value = false
}
const moreButton = ref(null)
const drawerClose = ref(null)
const isAuthenticated = ref(!!localStorage.getItem('AXON_MASTER_KEY'))

const activeNav = computed(() => NAV.find((item) => item.id === activePage.value) || NAV[0])
const navGroups = [
  { label: 'Workspace', pages: ['chat', 'tasks', 'workflows', 'crm', 'files'] },
  { label: 'Agent', pages: ['models', 'tools', 'memories', 'services', 'devices'] },
  { label: 'Reference', pages: ['docs'] },
].map(group => ({ label: group.label, items: group.pages.map(id => NAV.find(item => item.id === id)) }))
const activeGroup = computed(() =>
  navGroups.find(group => group.items.includes(activeNav.value))?.label || 'Workspace'
)
const settingsNav = NAV.find(item => item.id === 'settings')

// Mobile bottom tab bar (style.css shows it under 768px): the four primary
// destinations get a thumb-reach tab; every other page lives behind More,
// which opens the nav drawer. Change this list to re-pick the tabs.
const MOBILE_TABS = ['chat', 'workflows', 'tasks', 'crm']
const tabItems = computed(() => MOBILE_TABS.map((id) => NAV.find((n) => n.id === id)).filter(Boolean))
const moreActive = computed(() => !MOBILE_TABS.includes(activePage.value))

function navigate(id) {
  activePage.value = id
  visitedPages.value.add(id)
  if (sidebarOpen.value) closeDrawer()
  if (id === 'chat') nextTick(() => chatPage.value?.focusComposer())
  else nextTick(() => topbarSearchRef.value?.focus())
}

function toggleSidebar() {
  compactNavigation.value = !compactNavigation.value
  localStorage.setItem('axon.navWidth', compactNavigation.value ? 'compact' : 'expanded')
}

function openDrawer() {
  sidebarOpen.value = true
  nextTick(() => drawerClose.value?.focus())
}

function closeDrawer() {
  sidebarOpen.value = false
  nextTick(() => moreButton.value?.focus())
}

const wsDotClass = computed(() => {
  if (wsStatus.value === 'connected') return 'connected'
  if (wsStatus.value === 'connecting') return 'connecting'
  return 'disconnected'
})

const wsLabel = computed(() => {
  if (wsStatus.value === 'connected') return 'Connected'
  if (wsStatus.value === 'connecting') return 'Connecting'
  return 'Reconnecting'
})

// The topbar search field: bound to whatever scope the active page registered
// via useHeaderSearch(); hidden on pages with nothing to search.
const topbarSearch = headerSearchFor(activePage)
const topbarSearchRef = ref(null)

// "/" returns focus to the page search unless the user is already typing.
function onGlobalKeydown(e) {
  if (sidebarOpen.value && e.key === 'Escape') {
    closeDrawer()
    return
  }
  if (e.key !== '/' || e.ctrlKey || e.metaKey || e.altKey) return
  const t = e.target
  if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable)) return
  if (!topbarSearch.value) return
  e.preventDefault()
  topbarSearchRef.value?.focus()
}
// The bell is app-wide: the socket is opened here (not by ChatPage) so
// background notifications reach it from any page, and history is loaded up
// front so the badge is right before a single event arrives.
let unsubscribeWs = null

function onAppWsEvent(ev) {
  // Run-scoped notifications belong to ChatPage's own handler; the hub's
  // server-wide broadcasts carry an empty run_id.
  if (ev?.type !== 'notification' || ev.run_id) return
  pushWsNotification(ev)
  // Flash it too, so a job failing while the user is on another page is seen
  // immediately rather than only on the badge.
  const title = (ev.title || '').trim()
  const message = (ev.message || '').trim()
  toast(title ? `${title}\n${message}` : message || 'Notification', (ev.level || '') !== 'error')
}

function startRealtime() {
  if (unsubscribeWs) return
  unsubscribeWs = subscribe(onAppWsEvent)
  connectWs()
  loadNotifications()
}

// A dropped socket may have missed broadcasts; the persisted list is the source
// of truth, so re-sync whenever the connection comes back.
watch(wsStatus, (status, prev) => {
  if (status === 'connected' && prev !== 'connected') loadNotifications()
})

// Logging in doesn't reload the page, so the socket has to start on the flag
// flip too — not just on mount.
watch(isAuthenticated, (authed) => {
  if (authed) startRealtime()
})

onMounted(() => {
  desktopNavigation.addEventListener('change', onNavigationResize)
  window.addEventListener('keydown', onGlobalKeydown)
  if (isAuthenticated.value) startRealtime()
})
onUnmounted(() => {
  desktopNavigation.removeEventListener('change', onNavigationResize)
  window.removeEventListener('keydown', onGlobalKeydown)
  unsubscribeWs?.()
})

function reload() {
  window.location.reload()
}

async function logout() {
  if (sidebarOpen.value) closeDrawer()
  const ok = await confirmDialog('You will need to sign in again to access the dashboard.', {
    title: 'Sign out',
    confirmText: 'Sign out',
    danger: false,
  })
  if (!ok) return
  localStorage.removeItem('AXON_MASTER_KEY')
  isAuthenticated.value = false
  window.location.reload()
}
</script>

<template>
  <div v-if="!isAuthenticated">
    <LoginPage @login="isAuthenticated = true" />
  </div>
  <div
    v-else
    class="layout app-shell"
    :class="{ 'sidebar-collapsed': isSidebarCollapsed, 'sidebar-open': sidebarOpen }"
  >
    <aside
      class="sidebar"
      :class="{ open: sidebarOpen, collapsed: isSidebarCollapsed }"
    >
      <div class="sidebar-panel">
        <div class="sidebar-header-row">
          <div class="sidebar-brand-stack">
            <button
              class="brand-lockup"
              type="button"
              title="Reload dashboard"
              @click="reload"
            >
              <img
                src="/favicon.png"
                alt="Axon"
                class="logo-img"
              >
              <div
                v-if="!isSidebarCollapsed"
                class="brand-copy"
              >
                <span class="logo-text">Axon</span>
              </div>
            </button>

            <button
              class="shell-icon-btn shell-nav-toggle desktop-only"
              type="button"
              :title="isSidebarCollapsed ? 'Expand navigation' : 'Collapse navigation'"
              @click="toggleSidebar"
            >
              <svg
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  d="M6 5v14"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linecap="round"
                />
                <path
                  :d="isSidebarCollapsed ? 'M11 8l4 4-4 4' : 'M15 8l-4 4 4 4'"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </button>
          </div>

          <button
            ref="drawerClose"
            class="shell-icon-btn shell-nav-toggle mobile-only"
            type="button"
            title="Close navigation"
            @click="closeDrawer"
          >
            <svg
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                d="M18 6 6 18M6 6l12 12"
                fill="none"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
            </svg>
          </button>
        </div>

        <nav
          class="sidebar-nav"
          aria-label="Main navigation"
        >
          <div
            v-for="group in navGroups"
            :key="group.label"
            class="nav-group"
          >
            <h2
              v-if="!isSidebarCollapsed"
              class="nav-group-title"
            >
              {{ group.label }}
            </h2>
            <button
              v-for="item in group.items"
              :key="item.id"
              class="nav-item"
              :class="{ active: activePage === item.id }"
              :aria-current="activePage === item.id ? 'page' : undefined"
              :aria-label="item.label"
              :title="isSidebarCollapsed ? item.label : ''"
              type="button"
              @click="navigate(item.id)"
            >
              <span
                class="nav-icon"
                v-html="item.icon"
              />
              <span
                v-if="!isSidebarCollapsed"
                class="nav-label"
              >{{ item.label }}</span>
            </button>
          </div>
        </nav>

        <div class="sidebar-footer">
          <button
            class="nav-item"
            :class="{ active: activePage === 'settings' }"
            :aria-current="activePage === 'settings' ? 'page' : undefined"
            aria-label="Settings"

            :title="isSidebarCollapsed ? settingsNav.label : ''"
            type="button"
            @click="navigate('settings')"
          >
            <span
              class="nav-icon"
              v-html="settingsNav.icon"
            />
            <span
              v-if="!isSidebarCollapsed"
              class="nav-label"
            >{{ settingsNav.label }}</span>
          </button>
          <button
            class="nav-item shell-logout-btn"
            type="button"
            aria-label="Sign out"
            :title="isSidebarCollapsed ? 'Sign out' : ''"
            @click="logout"
          >
            <span class="nav-icon">
              <svg
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                stroke-width="1.8"
                stroke-linecap="round"
                stroke-linejoin="round"
                aria-hidden="true"
              >
                <path d="M10 4H5v16h5m4-12 4 4-4 4m4-4H9" />
              </svg>
            </span>
            <span
              v-if="!isSidebarCollapsed"
              class="nav-label"
            >Sign out</span>
          </button>
        </div>
      </div>
    </aside>

    <div
      v-if="sidebarOpen"
      class="sidebar-overlay open"
      @click="closeDrawer"
    />

    <main
      class="main"
      :inert="sidebarOpen"
    >
      <header class="shell-topbar">
        <div class="shell-topbar-left">
          <button
            class="shell-icon-btn shell-nav-toggle mobile-only"
            type="button"
            title="Open navigation"
            @click="openDrawer"
          >
            <svg
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                d="M4 7h16M4 12h16M4 17h16"
                fill="none"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
              />
            </svg>
          </button>

          <div
            class="shell-page-heading-row"
            aria-label="Current page"
          >
            <span class="shell-section">{{ activeGroup }}</span>
            <span
              class="breadcrumb-divider"
              aria-hidden="true"
            >/</span>
            <span class="shell-page-heading">{{ activeNav.label }}</span>
          </div>
        </div>

        <div class="shell-topbar-right">
          <SearchInput
            v-if="topbarSearch"
            :key="topbarSearch.placeholder"
            ref="topbarSearchRef"
            v-model="topbarSearch.query"
            class="shell-topbar-search"
            :autofocus="!sidebarOpen"
            :placeholder="topbarSearch.placeholder"
            @keyup.enter="topbarSearch.onSubmit?.()"
          />
          <NotificationBell />
          <div
            class="shell-status-chip"
            :title="wsLabel"
          >
            <span
              class="ws-dot"
              :class="wsDotClass"
            />
            <span class="connection-label">{{ wsLabel }}</span>
          </div>
        </div>
      </header>

      <div class="main-scroll">
        <section
          v-for="item in NAV"
          :id="`page-${item.id}`"
          :key="item.id"
          class="page"
          :class="{ active: activePage === item.id, 'page-flush': FLUSH_PAGES.has(item.id) }"
          :style="{ display: activePage === item.id ? 'flex' : 'none' }"
        >
          <header
            v-if="!FLUSH_PAGES.has(item.id)"
            class="workspace-heading"
          >
            <h1>{{ item.label }}</h1>
            <p>{{ item.description }}</p>
          </header>
          <component
            :is="PAGES[item.id]"
            v-if="activePage === item.id || (KEEP_MOUNTED.has(item.id) && visitedPages.has(item.id))"
            :ref="item.id === 'chat' ? setChatPage : undefined"
            @open-chat="navigate('chat')"
          />
        </section>
      </div>
    </main>

    <nav
      class="mobile-tabbar"
      :inert="sidebarOpen"
      aria-label="Primary"
    >
      <button
        v-for="item in tabItems"
        :key="item.id"
        class="tabbar-item"
        :class="{ active: activePage === item.id }"
        :aria-label="item.label"

        :aria-current="activePage === item.id ? 'page' : undefined"
        type="button"
        @click="navigate(item.id)"
      >
        <span
          class="tabbar-icon"
          v-html="item.icon"
        />
        <span class="tabbar-label">{{ item.label }}</span>
      </button>
      <button
        ref="moreButton"
        class="tabbar-item"
        :aria-expanded="sidebarOpen"
        :class="{ active: moreActive }"

        type="button"
        @click="openDrawer"
      >
        <span class="tabbar-icon"><svg
          viewBox="0 0 24 24"
          aria-hidden="true"
        ><circle
          cx="5"
          cy="12"
          r="1.9"
          fill="currentColor"
        /><circle
          cx="12"
          cy="12"
          r="1.9"
          fill="currentColor"
        /><circle
          cx="19"
          cy="12"
          r="1.9"
          fill="currentColor"
        /></svg></span>
        <span class="tabbar-label">More</span>
      </button>
    </nav>
  </div>

  <ConfirmDialog />
  <PromptDialog />
  <ToastHost />
</template>
