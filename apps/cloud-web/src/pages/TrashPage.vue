<script setup lang="ts">
// The trash (ADR 0062, ADR 0065): the snapshots the user deleted, or that retention expired. Restore brings one back,
// as a kept snapshot. Delete permanently removes it for good, after a confirmation in a modal. The list comes in pages (ADR 0066):
// "Load more" adds the next one.
import { ConfirmDialog, EmptyState, IconButton } from '@gtt/ui/components'
import ArrowLeftIcon from '@gtt/ui/icons/arrow-left.svg?component'
import RestoreIcon from '@gtt/ui/icons/restore.svg?component'
import TrashIcon from '@gtt/ui/icons/trash.svg?component'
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
/** The snapshot whose permanent deletion waits for an answer. */
const confirming = ref<TrashedSnapshot | null>(null)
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
    <div class="page-head">
      <PageHeading>Trash</PageHeading>
      <div class="page-head__actions">
        <RouterLink class="btn btn--quiet" to="saves">
          <ArrowLeftIcon class="icon" aria-hidden="true" />
          All saves
        </RouterLink>
      </div>
    </div>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <StatusMessage :message="status" />
    <p v-if="items === null && !error" class="muted">Loading…</p>
    <section v-else-if="items" class="panel" aria-label="Snapshots in the trash">
      <EmptyState v-if="items.length === 0" :icon="TrashIcon" title="The trash is empty." />
      <div v-else class="table-wrap">
        <table class="table table--stack">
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
            <tr v-for="item in items" :key="item.snapshot.id">
              <td>
                <RouterLink
                  class="name-link"
                  to="save"
                  :params="{ userGameId: item.snapshot.user_game_id }"
                  >{{ item.game_display_name }}</RouterLink
                >
              </td>
              <td data-label="Snapshot">{{ formatDateTime(item.snapshot.created_at) }}</td>
              <td class="nowrap" data-label="Size">{{ formatBytes(item.snapshot.total_size) }}</td>
              <td data-label="Deleted">{{ formatDateTime(item.snapshot.deleted_at) }}</td>
              <td data-label="Purged">{{ formatDateTime(item.purge_at) }}</td>
              <td class="table__actions tooltip-end">
                <span class="table__buttons">
                  <IconButton
                    :label="`Restore the snapshot of ${item.game_display_name} from ${formatDateTime(item.snapshot.created_at)}`"
                    :icon="RestoreIcon"
                    :disabled="busy"
                    @click="restore(item)"
                  />
                  <IconButton
                    :label="`Delete the snapshot of ${item.game_display_name} from ${formatDateTime(item.snapshot.created_at)} permanently`"
                    :icon="TrashIcon"
                    :disabled="busy"
                    @click="confirming = item"
                  />
                </span>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <button
        v-if="nextBefore !== null"
        type="button"
        class="btn btn--quiet load-more"
        :disabled="loadingMore"
        @click="loadMore"
      >
        Load more
      </button>
    </section>
    <ConfirmDialog
      v-if="confirming"
      title="Delete permanently?"
      confirm-label="Delete permanently"
      :icon="TrashIcon"
      negative
      :busy="busy"
      @confirm="purge(confirming)"
      @cancel="confirming = null"
    >
      <p>
        The snapshot of {{ confirming.game_display_name }} from
        {{ formatDateTime(confirming.snapshot.created_at) }} is deleted for good. This cannot be
        undone.
      </p>
    </ConfirmDialog>
  </section>
</template>
