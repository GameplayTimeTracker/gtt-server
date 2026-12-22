<script setup lang="ts">
// The logo, the main navigation and the logout button (ADR 0093 § 4). The links show what the user can do; the server
// decides. Each item is a button with an icon: with its name on a wide window, with the name as a tooltip on a
// narrower one, and in a side menu at a phone's width. The header leaves the window on a scroll down and comes back on
// a scroll up, and whenever something in it gets the focus.
import { IconButton } from '@gtt/ui/components'
import LogOutIcon from '@gtt/ui/icons/log-out.svg?component'
import LogoIcon from '@gtt/ui/icons/logo.svg?component'
import MenuIcon from '@gtt/ui/icons/menu.svg?component'
import { useRoute, useRouter } from '@gtt/ui/router'
import { computed, nextTick, ref, watch } from 'vue'
import { isApiError } from '../api/client'
import { logout } from '../api/endpoints'
import { useHideOnScroll } from '../composables/useHideOnScroll'
import { publicName } from '../format'
import { describeError } from '../messages'
import { clearPending } from '../oauth'
import type { routes } from '../routes'
import { clearSession, sessionState } from '../stores/session'
import { navItems, sectionMark } from './navItems'
import SideMenu from './SideMenu.vue'
import UserAvatar from './UserAvatar.vue'

const router = useRouter<typeof routes>()
const route = useRoute<typeof routes>()
const user = computed(() => sessionState.user)
const items = computed(() =>
  user.value && !user.value.must_change_password ? navItems(user.value) : [],
)
const error = ref<string | null>(null)
const busy = ref(false)
const menuOpen = ref(false)
const { hidden, show } = useHideOnScroll()

// A new page starts with its header.
watch(() => route.path, show)

async function closeMenu(focusButton: boolean): Promise<void> {
  menuOpen.value = false
  if (!focusButton) return
  await nextTick()
  document.getElementById('menu-button')?.focus()
}

async function logOut(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = null
  try {
    await logout()
  } catch (thrown) {
    // A 401 means the session was already gone, which is what the user wanted.
    if (!isApiError(thrown)) throw thrown
    if (thrown.code !== 'auth.unauthenticated') {
      error.value = describeError(thrown)
      busy.value = false
      menuOpen.value = false
      return
    }
  }
  clearSession()
  // A pairing request that waited for this session must not wait for the next login (ADR 0043).
  clearPending()
  busy.value = false
  menuOpen.value = false
  await router.replace('login')
}
</script>

<template>
  <header class="app-header" :class="{ 'app-header--hidden': hidden }" @focusin="show">
    <div class="app-header__bar">
      <RouterLink class="app-header__brand" to="home">
        <LogoIcon class="icon" aria-hidden="true" />
        <span>GTT Cloud</span>
      </RouterLink>
      <nav v-if="items.length > 0" class="app-header__nav" aria-label="Main">
        <RouterLink
          v-for="item in items"
          :key="item.label"
          v-bind="sectionMark(route.name, item.to, item.below)"
          class="nav-item"
          :to="item.to"
        >
          <component :is="item.icon" class="icon" aria-hidden="true" />
          <span class="nav-item__label">{{ item.label }}</span>
        </RouterLink>
      </nav>
      <div
        v-if="user"
        class="app-header__user tooltip-end"
        :class="{ 'app-header__user--bar': items.length > 0 }"
      >
        <UserAvatar :name="publicName(user)" :avatar="user.avatar" :size="32" />
        <span class="app-header__name">{{ publicName(user) }}</span>
        <IconButton
          label="Log out"
          :icon="LogOutIcon"
          tooltip-below
          class="app-header__logout"
          :disabled="busy"
          @click="logOut"
        />
      </div>
      <div v-if="items.length > 0" class="app-header__menu tooltip-end">
        <IconButton
          id="menu-button"
          label="Open the menu"
          :icon="MenuIcon"
          tooltip-below
          aria-haspopup="dialog"
          :aria-expanded="menuOpen"
          @click="menuOpen = true"
        />
      </div>
    </div>
    <p v-if="error" class="alert app-header__error" role="alert">{{ error }}</p>
  </header>
  <SideMenu
    v-if="menuOpen && user"
    :user="user"
    :items="items"
    :busy="busy"
    @close="closeMenu(true)"
    @log-out="logOut"
  />
</template>

<style scoped>
.app-header {
  position: sticky;
  top: 0;
  z-index: 50;
  border-bottom: 1px solid var(--color-border);
  background: var(--color-surface);
  transition: transform calc(200ms * var(--motion-scale)) ease-out;
}

.app-header--hidden {
  transform: translateY(-100%);
}

/* One height, signed in or not (audit W3). */
.app-header__bar {
  display: flex;
  align-items: center;
  gap: 1rem;
  box-sizing: border-box;
  height: var(--header-height);
  padding: 0 1rem;
}

.app-header__brand {
  display: inline-flex;
  flex: none;
  align-items: center;
  gap: 0.5rem;
  color: var(--color-text);
  font-size: 1.125rem;
  font-weight: 700;
  text-decoration: none;
  white-space: nowrap;
}

.app-header__brand .icon {
  color: var(--color-link);
  --icon-size: 1.75rem;
}

.app-header__nav {
  display: flex;
  flex: 1;
  gap: 0.125rem;
}

.app-header__user {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  margin-left: auto;
}

.app-header__name {
  color: var(--color-text-muted);
}

.app-header__menu {
  display: none;
  margin-left: auto;
}

.app-header__error {
  margin: 0 1rem 0.75rem;
}

/* The name beside the picture needs a very wide window; the picture and Profile show who is signed in. */
@media (max-width: 95.99rem) {
  .app-header__user--bar .app-header__name {
    display: none;
  }
}

/* No place for the names: the item is its icon, and its name is the tooltip. */
@media (min-width: 48rem) and (max-width: 77.99rem) {
  .app-header__nav .nav-item {
    position: relative;
    justify-content: center;
    width: 2.5rem;
    padding: 0;
  }

  .nav-item__label {
    position: absolute;
    top: calc(100% + 0.375rem);
    left: 50%;
    z-index: 20;
    padding: 0.375rem 0.625rem;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-sm);
    background: var(--color-surface);
    box-shadow: var(--shadow-raised);
    color: var(--color-text);
    font-weight: 400;
    pointer-events: none;
    opacity: 0;
    transform: translateX(-50%);
  }

  .nav-item:hover .nav-item__label,
  .nav-item:focus-visible .nav-item__label {
    opacity: 1;
  }
}

@media (max-width: 47.99rem) {
  .app-header__nav,
  .app-header__user--bar {
    display: none;
  }

  .app-header__menu {
    display: block;
  }
}
</style>
