<script setup lang="ts">
// The saves overview (ADR 0065): the user's storage use against the quota, and the games that have snapshots.
import { computed, onMounted, ref } from 'vue'
import type { StorageUsage, UserGame } from '../api/bindings'
import { isApiError } from '../api/client'
import { getMyStorage, listUserGames } from '../api/endpoints'
import PageHeading from '../components/PageHeading.vue'
import { formatBytes, formatDateTime } from '../format'
import { describeError } from '../messages'

const games = ref<UserGame[] | null>(null)
const storage = ref<StorageUsage | null>(null)
const error = ref<string | null>(null)

const withSnapshots = computed(() =>
  (games.value ?? [])
    .filter((game) => (game.snapshot_count ?? 0) > 0)
    .toSorted((a, b) => (b.latest_snapshot_at ?? '').localeCompare(a.latest_snapshot_at ?? '')),
)

onMounted(async () => {
  try {
    ;[games.value, storage.value] = await Promise.all([listUserGames(), getMyStorage()])
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  }
})
</script>

<template>
  <section class="page">
    <PageHeading>Saves</PageHeading>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <p v-else-if="games === null || storage === null" class="muted">Loading…</p>
    <template v-else>
      <section class="panel" aria-labelledby="storage-title">
        <h2 id="storage-title">Storage</h2>
        <template v-if="storage.quota_bytes !== null && storage.quota_bytes !== undefined">
          <p>
            {{ formatBytes(storage.used_bytes) }} of {{ formatBytes(storage.quota_bytes) }} used
          </p>
          <progress
            class="storage-bar"
            aria-label="Storage used"
            :max="storage.quota_bytes"
            :value="Math.min(storage.used_bytes, storage.quota_bytes)"
          ></progress>
        </template>
        <p v-else>{{ formatBytes(storage.used_bytes) }} used. Quota: Unlimited.</p>
        <p v-if="storage.reserved_bytes > 0" class="muted">
          {{ formatBytes(storage.reserved_bytes) }} reserved for uploads in progress.
        </p>
        <p class="muted">The trash counts too, until its snapshots are purged.</p>
      </section>

      <section class="panel" aria-labelledby="games-title">
        <h2 id="games-title">Games with saves</h2>
        <p v-if="withSnapshots.length === 0" class="muted">
          No saves are stored yet. Turn on cloud sync in the desktop app to back up your saves.
        </p>
        <ul v-else class="rows">
          <li v-for="game in withSnapshots" :key="game.id" class="row">
            <div class="row__main">
              <RouterLink to="save" :params="{ userGameId: game.id }">{{
                game.display_name
              }}</RouterLink>
              <span class="muted">
                {{ game.snapshot_count }}
                {{ game.snapshot_count === 1 ? 'snapshot' : 'snapshots' }}
                <template v-if="game.latest_snapshot_at">
                  · newest {{ formatDateTime(game.latest_snapshot_at) }}
                </template>
              </span>
            </div>
          </li>
        </ul>
        <p><RouterLink to="savesTrash">Trash</RouterLink></p>
      </section>
    </template>
  </section>
</template>

<style scoped>
.storage-bar {
  width: 100%;
  max-width: 30rem;
}
</style>
