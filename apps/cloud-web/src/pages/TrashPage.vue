<script setup lang="ts">
// The trash (ADR 0062, ADR 0065): the snapshots the user deleted, or that retention expired. Restore brings one back,
// as a kept snapshot. Delete permanently removes it for good, after a confirmation. The list comes in pages (ADR 0066):
// "Load more" adds the next one.
import { onMounted, ref } from 'vue'
import { isApiError } from '../api/client'
import { getTrash, purgeSnapshot, undeleteSnapshot } from '../api/endpoints'
import type { TrashedSnapshot } from '../api/bindings'
import PageHeading from '../components/PageHeading.vue'
import StatusMessage from '../components/StatusMessage.vue'
import { formatBytes, formatDateTime } from '../format'
import { describeError } from '../messages'

const items = ref<TrashedSnapshot[] | null>(null)
const nextBefore = ref<string | null>(null)
const loadingMore = ref(false)
const error = ref<string | null>(null)
const status = ref<string | null>(null)
const confirming = ref<string | null>(null)
const busy = ref(false)

async function load(): Promise<void> {
  try {
    const page = await getTrash()
    items.value = page.snapshots
    nextBefore.value = page.next_before ?? null
    error.value = null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  }
}

async function loadMore(): Promise<void> {
  if (nextBefore.value === null || loadingMore.value) return
  loadingMore.value = true
  error.value = null
  try {
    const page = await getTrash(nextBefore.value)
    items.value = [...(items.value ?? []), ...page.snapshots]
    nextBefore.value = page.next_before ?? null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  }
  loadingMore.value = false
}

async function act(item: TrashedSnapshot, task: () => Promise<void>, done: string): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = status.value = null
  try {
    await task()
    items.value = (items.value ?? []).filter((i) => i.snapshot.id !== item.snapshot.id)
    status.value = done
    confirming.value = null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    const message = describeError(thrown)
    confirming.value = null
    // Not in the trash any more (restored or purged elsewhere): the list shows the truth.
    if (thrown.code === 'snapshots.not_in_trash' || thrown.code === 'not_found') await load()
    error.value = message
  } finally {
    busy.value = false
  }
}

const restore = (item: TrashedSnapshot) =>
  act(
    item,
    async () => void (await undeleteSnapshot(item.snapshot.id)),
    'The snapshot was restored.',
  )
const purge = (item: TrashedSnapshot) =>
  act(item, () => purgeSnapshot(item.snapshot.id), 'The snapshot was deleted permanently.')

onMounted(load)
</script>

<template>
  <section class="page">
    <PageHeading>Trash</PageHeading>
    <p><RouterLink to="saves">All saves</RouterLink></p>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <StatusMessage :message="status" />
    <p v-if="items === null && !error" class="muted">Loading…</p>
    <p v-else-if="items !== null && items.length === 0" class="muted">The trash is empty.</p>
    <div v-else-if="items" class="table-wrap">
      <table class="table">
        <caption class="visually-hidden">
          Snapshots in the trash
        </caption>
        <thead>
          <tr>
            <th scope="col">Game</th>
            <th scope="col">Snapshot</th>
            <th scope="col">Size</th>
            <th scope="col">Deleted</th>
            <th scope="col">Purged</th>
            <th scope="col"><span class="visually-hidden">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          <template v-for="item in items" :key="item.snapshot.id">
            <tr>
              <td>
                <RouterLink to="save" :params="{ userGameId: item.snapshot.user_game_id }">{{
                  item.game_display_name
                }}</RouterLink>
              </td>
              <td>{{ formatDateTime(item.snapshot.created_at) }}</td>
              <td>{{ formatBytes(item.snapshot.total_size) }}</td>
              <td>{{ formatDateTime(item.snapshot.deleted_at) }}</td>
              <td>{{ formatDateTime(item.purge_at) }}</td>
              <td class="actions">
                <button
                  type="button"
                  class="btn btn--quiet"
                  :disabled="busy"
                  :aria-label="`Restore the snapshot of ${item.game_display_name} from ${formatDateTime(item.snapshot.created_at)}`"
                  @click="restore(item)"
                >
                  Restore
                </button>
                <button
                  v-if="confirming !== item.snapshot.id"
                  type="button"
                  class="btn btn--negative"
                  :aria-label="`Delete the snapshot of ${item.game_display_name} from ${formatDateTime(item.snapshot.created_at)} permanently`"
                  @click="confirming = item.snapshot.id"
                >
                  Delete permanently
                </button>
              </td>
            </tr>
            <tr v-if="confirming === item.snapshot.id">
              <td colspan="6">
                <div class="confirm" role="group" aria-label="Delete permanently?">
                  <p>
                    Delete the snapshot of {{ item.game_display_name }} from
                    {{ formatDateTime(item.snapshot.created_at) }} permanently? This cannot be
                    undone.
                  </p>
                  <button
                    type="button"
                    class="btn btn--negative"
                    :disabled="busy"
                    @click="purge(item)"
                  >
                    Yes, delete permanently
                  </button>
                  <button
                    type="button"
                    class="btn btn--quiet"
                    :disabled="busy"
                    @click="confirming = null"
                  >
                    Keep
                  </button>
                </div>
              </td>
            </tr>
          </template>
        </tbody>
      </table>
    </div>
    <button
      v-if="items !== null && nextBefore !== null"
      type="button"
      class="btn btn--quiet"
      :disabled="loadingMore"
      @click="loadMore"
    >
      Load more
    </button>
  </section>
</template>

<style scoped>
.table-wrap {
  overflow-x: auto;
}

.table {
  width: 100%;
  border-collapse: collapse;
}

.table th,
.table td {
  padding: 0.375rem 0.75rem;
  text-align: left;
}

.table th {
  border-bottom: 1px solid var(--color-text-muted);
  font-weight: 600;
}

.table td {
  border-bottom: 1px solid var(--color-border);
}

.actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
}

.confirm {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.confirm p {
  flex-basis: 100%;
  margin: 0;
}
</style>
