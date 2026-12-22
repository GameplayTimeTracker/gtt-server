<script setup lang="ts">
// The navigation at a phone's width (ADR 0093 § 4): a side bar over the page, with every item, the user and Log out.
// It is a modal dialog: the focus moves to the link of the open page, Tab stays inside, and Escape, a click beside it or a chosen page close
// it. The header gives the focus back to the menu button.
import { IconButton, useModalKeys } from '@gtt/ui/components'
import LogOutIcon from '@gtt/ui/icons/log-out.svg?component'
import CloseIcon from '@gtt/ui/icons/x.svg?component'
import { useRoute } from '@gtt/ui/router'
import { onMounted, ref } from 'vue'
import type { User } from '../api/bindings'
import { publicName } from '../format'
import type { routes } from '../routes'
import { type NavItem, sectionMark } from './navItems'
import UserAvatar from './UserAvatar.vue'

defineProps<{ user: User; items: readonly NavItem[]; busy: boolean }>()
const emit = defineEmits<{ close: []; logOut: [] }>()

const route = useRoute<typeof routes>()
const root = ref<HTMLElement | null>(null)
useModalKeys(root, () => emit('close'))
onMounted(() => {
  const links = root.value?.querySelectorAll<HTMLElement>('nav a')
  const current = root.value?.querySelector<HTMLElement>('nav a[aria-current]')
  ;(current ?? links?.[0])?.focus()
})
</script>

<template>
  <div class="side-menu-backdrop" @click.self="emit('close')">
    <section ref="root" class="side-menu" role="dialog" aria-modal="true" aria-label="Menu">
      <header class="side-menu__head tooltip-end">
        <UserAvatar :name="publicName(user)" :avatar="user.avatar" :size="36" />
        <strong class="side-menu__name">{{ publicName(user) }}</strong>
        <IconButton label="Close the menu" :icon="CloseIcon" tooltip-below @click="emit('close')" />
      </header>
      <nav class="side-menu__nav" aria-label="Main">
        <RouterLink
          v-for="item in items"
          :key="item.label"
          v-bind="sectionMark(route.name, item.to, item.below)"
          class="nav-item"
          :to="item.to"
          @click="emit('close')"
        >
          <component :is="item.icon" class="icon" aria-hidden="true" />
          <span>{{ item.label }}</span>
        </RouterLink>
      </nav>
      <button type="button" class="btn btn--quiet" :disabled="busy" @click="emit('logOut')">
        <LogOutIcon class="icon" aria-hidden="true" />
        Log out
      </button>
    </section>
  </div>
</template>

<style scoped>
.side-menu-backdrop {
  position: fixed;
  inset: 0;
  z-index: 90;
  background: var(--color-scrim);
}

.side-menu {
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  display: flex;
  flex-direction: column;
  gap: 1rem;
  box-sizing: border-box;
  width: min(18rem, 85vw);
  padding: 0.75rem 1rem 1rem;
  overflow-y: auto;
  border-left: 1px solid var(--color-border);
  background: var(--color-surface);
  box-shadow: var(--shadow-raised);
  animation: slide-in calc(180ms * var(--motion-scale)) ease-out;
}

@keyframes slide-in {
  from {
    transform: translateX(100%);
  }
}

.side-menu__head {
  display: flex;
  align-items: center;
  gap: 0.75rem;
}

.side-menu__name {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
}

.side-menu__nav {
  display: flex;
  flex: 1;
  flex-direction: column;
  gap: 0.25rem;
}
</style>
