<script setup lang="ts">
// The links between the admin pages. A link shows only when the user holds the permission of its page.
import { computed } from 'vue'
import { hasPermission, sessionState } from '../stores/session'

const canManageUsers = computed(() => hasPermission(sessionState.user, 'users.manage'))
const canViewStorage = computed(() => hasPermission(sessionState.user, 'storage.view'))
const canChangeSettings = computed(() => hasPermission(sessionState.user, 'server.settings'))
const canMergeCatalog = computed(() => hasPermission(sessionState.user, 'catalog.merge'))
const canReadAudit = computed(() => hasPermission(sessionState.user, 'audit.read'))
</script>

<template>
  <nav class="admin-nav" aria-label="Admin">
    <RouterLink v-if="canManageUsers" to="adminUsers">Users</RouterLink>
    <RouterLink v-if="canManageUsers" to="adminInvites">Invites</RouterLink>
    <RouterLink v-if="canViewStorage" to="adminStorage">Storage</RouterLink>
    <RouterLink v-if="canChangeSettings" to="adminSettings">Settings</RouterLink>
    <RouterLink v-if="canChangeSettings" to="adminSgdb">SGDB</RouterLink>
    <RouterLink v-if="canMergeCatalog" to="adminCatalog">Catalog</RouterLink>
    <RouterLink v-if="canReadAudit" to="adminAudit">Audit log</RouterLink>
  </nav>
</template>

<style scoped>
.admin-nav {
  display: flex;
  gap: 1rem;
  padding-bottom: 0.5rem;
  border-bottom: 1px solid var(--color-border);
}

.admin-nav a[aria-current='page'] {
  color: var(--color-text);
  font-weight: 600;
}
</style>
