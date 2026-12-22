<script setup lang="ts">
// The links between the admin pages. A link shows only when the user holds the permission of its page.
import { useRoute } from '@gtt/ui/router'
import { computed } from 'vue'
import type { routes } from '../routes'
import { hasPermission, sessionState } from '../stores/session'
import { sectionMark } from './navItems'

const canManageUsers = computed(() => hasPermission(sessionState.user, 'users.manage'))
const canViewStorage = computed(() => hasPermission(sessionState.user, 'storage.view'))
const canChangeSettings = computed(() => hasPermission(sessionState.user, 'server.settings'))
const canMergeCatalog = computed(() => hasPermission(sessionState.user, 'catalog.merge'))
const canReadAudit = computed(() => hasPermission(sessionState.user, 'audit.read'))
// The saves of one user belong to the page that lists the users: Users, or Storage without `users.manage`.
const route = useRoute<typeof routes>()
const usersMark = computed(() => sectionMark(route.name, 'adminUsers', ['adminUserSaves']))
const storageMark = computed(() =>
  canManageUsers.value ? {} : sectionMark(route.name, 'adminStorage', ['adminUserSaves']),
)
</script>

<template>
  <nav class="admin-nav" aria-label="Admin">
    <RouterLink class="nav-item" v-if="canManageUsers" v-bind="usersMark" to="adminUsers"
      >Users</RouterLink
    >
    <RouterLink class="nav-item" v-if="canManageUsers" to="adminInvites">Invites</RouterLink>
    <RouterLink class="nav-item" v-if="canViewStorage" v-bind="storageMark" to="adminStorage"
      >Storage</RouterLink
    >
    <RouterLink class="nav-item" v-if="canChangeSettings" to="adminSettings">Settings</RouterLink>
    <RouterLink class="nav-item" v-if="canChangeSettings" to="adminSgdb">SGDB</RouterLink>
    <RouterLink class="nav-item" v-if="canMergeCatalog" to="adminCatalog">Catalog</RouterLink>
    <RouterLink class="nav-item" v-if="canReadAudit" to="adminAudit">Audit log</RouterLink>
  </nav>
</template>

<style scoped>
.admin-nav {
  display: flex;
  flex-wrap: wrap;
  gap: 0.25rem;
  padding-bottom: 0.75rem;
  border-bottom: 1px solid var(--color-border);
}
</style>
