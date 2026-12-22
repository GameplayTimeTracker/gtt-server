<script setup lang="ts">
// The saves of one game (ADR 0065): its snapshots in pages, each with a file list, Download zip and Delete, and the
// retention policies.
import { EmptyState } from '@gtt/ui/components'
import ArrowLeftIcon from '@gtt/ui/icons/arrow-left.svg?component'
import GamepadIcon from '@gtt/ui/icons/gamepad.svg?component'
import HardDriveIcon from '@gtt/ui/icons/hard-drive.svg?component'
import TrashIcon from '@gtt/ui/icons/trash.svg?component'
import { useRoute } from '@gtt/ui/router'
import { onMounted, ref } from 'vue'
import type { UserGameDetail } from '../api/bindings'
import { isApiError } from '../api/client'
import { getUserGame, listSnapshotPage } from '../api/endpoints'
import type { Snapshot } from '../api/bindings'
import PageHeading from '../components/PageHeading.vue'
import RetentionEditor from '../components/RetentionEditor.vue'
import SnapshotRow from '../components/SnapshotRow.vue'
import StatusMessage from '../components/StatusMessage.vue'
import { describeError } from '../messages'
import type { routes } from '../routes'
import NotFoundPage from './NotFoundPage.vue'

const route = useRoute<typeof routes>()
const gameId = (route.params as { userGameId?: string }).userGameId ?? ''

const detail = ref<UserGameDetail | null>(null)
const snapshots = ref<Snapshot[]>([])
const nextBefore = ref<string | null>(null)
const loading = ref(true)
const loadingMore = ref(false)
const error = ref<string | null>(null)
const missing = ref(false)
const status = ref<string | null>(null)

function fail(thrown: unknown): void {
  if (!isApiError(thrown)) throw thrown
  if (thrown.code === 'not_found') missing.value = true
  else error.value = describeError(thrown)
}

async function loadFirst(): Promise<void> {
  loading.value = true
  error.value = null
  try {
    const page = await listSnapshotPage(gameId)
    snapshots.value = page.snapshots
    nextBefore.value = page.next_before ?? null
  } catch (thrown) {
    fail(thrown)
  }
  loading.value = false
}

async function loadMore(): Promise<void> {
  if (nextBefore.value === null || loadingMore.value) return
  loadingMore.value = true
  error.value = null
  try {
    const page = await listSnapshotPage(gameId, nextBefore.value)
    snapshots.value = [...snapshots.value, ...page.snapshots]
    nextBefore.value = page.next_before ?? null
  } catch (thrown) {
    fail(thrown)
  }
  loadingMore.value = false
}

function onDeleted(snapshot: Snapshot): void {
  snapshots.value = snapshots.value.filter((s) => s.id !== snapshot.id)
  status.value = 'The snapshot moved to the trash.'
}

async function onTrashed(): Promise<void> {
  await loadFirst()
}

onMounted(async () => {
  try {
    detail.value = await getUserGame(gameId)
  } catch (thrown) {
    fail(thrown)
    return
  }
  await loadFirst()
})
</script>

<template>
  <NotFoundPage v-if="missing" />
  <section v-else class="page">
    <div class="page-head">
      <PageHeading>{{ detail?.user_game.display_name ?? 'Saves' }}</PageHeading>
      <div class="page-head__actions">
        <RouterLink class="btn btn--quiet" to="saves">
          <ArrowLeftIcon class="icon" aria-hidden="true" />
          All saves
        </RouterLink>
        <RouterLink class="btn btn--quiet" to="game" :params="{ id: gameId }">
          <GamepadIcon class="icon" aria-hidden="true" />
          Game page
        </RouterLink>
        <RouterLink class="btn btn--quiet" to="savesTrash">
          <TrashIcon class="icon" aria-hidden="true" />
          Trash
        </RouterLink>
      </div>
    </div>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <p v-else-if="detail === null" class="muted">Loading…</p>
    <template v-else>
      <section class="panel" aria-labelledby="snapshots-title">
        <h2 id="snapshots-title">Snapshots</h2>
        <StatusMessage :message="status" />
        <p v-if="loading" class="muted">Loading…</p>
        <EmptyState
          v-else-if="snapshots.length === 0"
          :icon="HardDriveIcon"
          title="This game has no snapshots."
        />
        <div v-else class="table-wrap">
          <table class="table table--stack">
            <caption class="visually-hidden">
              Snapshots, newest first
            </caption>
            <thead>
              <tr>
                <th scope="col">Time</th>
                <th scope="col">Trigger</th>
                <th scope="col">Device</th>
                <th scope="col">Files</th>
                <th scope="col">Size</th>
                <th scope="col"><span class="visually-hidden">Status</span></th>
                <th scope="col"><span class="visually-hidden">Actions</span></th>
              </tr>
            </thead>
            <SnapshotRow
              v-for="snapshot in snapshots"
              :key="snapshot.id"
              :snapshot="snapshot"
              @deleted="onDeleted"
            />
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

      <RetentionEditor :user-game-id="gameId" @trashed="onTrashed" />
    </template>
  </section>
</template>
