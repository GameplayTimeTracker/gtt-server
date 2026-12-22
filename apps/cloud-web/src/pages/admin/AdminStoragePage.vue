<script setup lang="ts">
// Admin: the storage use of every user and the free space of the data volume (ADR 0064, ADR 0065). The server sorts
// the users, largest first. An admin with `files.read_any` gets a link to each user's saves (ADR 0066): an admin without
// `users.manage` cannot open the user list, which has the other link.
import { computed, onMounted, ref } from 'vue'
import type { AdminStorage } from '../../api/bindings'
import { isApiError } from '../../api/client'
import { getAdminStorage } from '../../api/endpoints'
import AdminNav from '../../components/AdminNav.vue'
import PageHeading from '../../components/PageHeading.vue'
import { formatBytes } from '../../format'
import { describeError } from '../../messages'
import { hasPermission, sessionState } from '../../stores/session'

const storage = ref<AdminStorage | null>(null)
const error = ref<string | null>(null)
const canReadSaves = computed(() => hasPermission(sessionState.user, 'files.read_any'))

onMounted(async () => {
  try {
    storage.value = await getAdminStorage()
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  }
})
</script>

<template>
  <section class="page">
    <PageHeading>Storage</PageHeading>
    <AdminNav />
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <p v-else-if="storage === null" class="muted">Loading…</p>
    <template v-else>
      <section class="panel" aria-labelledby="volume-title">
        <h2 id="volume-title">Data volume</h2>
        <p>
          {{ formatBytes(storage.volume_free_bytes) }} free of
          {{ formatBytes(storage.volume_total_bytes) }}
        </p>
        <progress
          class="usage-bar"
          aria-label="Data volume used"
          :max="storage.volume_total_bytes"
          :value="Math.max(0, storage.volume_total_bytes - storage.volume_free_bytes)"
        ></progress>
        <p class="muted">
          Saves use {{ formatBytes(storage.total_used_bytes) }}, and uploads in progress reserve
          {{ formatBytes(storage.total_reserved_bytes) }}.
        </p>
      </section>

      <section class="panel" aria-labelledby="users-title">
        <h2 id="users-title">Users</h2>
        <div class="table-wrap">
          <table class="table table--stack">
            <caption class="visually-hidden">
              Storage by user, largest first
            </caption>
            <thead>
              <tr>
                <th scope="col">User</th>
                <th scope="col">Used</th>
                <th scope="col">Reserved</th>
                <th scope="col">Quota</th>
                <th scope="col">Snapshots</th>
                <th scope="col">In the trash</th>
                <th v-if="canReadSaves" scope="col">
                  <span class="visually-hidden">Saves</span>
                </th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="row in storage.users" :key="row.user_id">
                <td>
                  <span class="user-cell">
                    <strong>{{ row.username }}</strong>
                    <span v-if="!row.is_active" class="tag">Disabled</span>
                  </span>
                </td>
                <td class="nowrap" data-label="Used">{{ formatBytes(row.used_bytes) }}</td>
                <td class="nowrap" data-label="Reserved">{{ formatBytes(row.reserved_bytes) }}</td>
                <td class="nowrap" data-label="Quota">
                  {{ row.quota_bytes == null ? 'Unlimited' : formatBytes(row.quota_bytes) }}
                </td>
                <td data-label="Snapshots">{{ row.snapshot_count }}</td>
                <td data-label="In the trash">{{ row.trashed_snapshot_count }}</td>
                <td v-if="canReadSaves" class="table__actions">
                  <RouterLink
                    class="btn btn--quiet"
                    to="adminUserSaves"
                    :params="{ id: row.user_id }"
                    :aria-label="`Saves of ${row.username}`"
                  >
                    Saves
                  </RouterLink>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </section>
    </template>
  </section>
</template>

<style scoped>
.user-cell {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.25rem 0.5rem;
}
</style>
