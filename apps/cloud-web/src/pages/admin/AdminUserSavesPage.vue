<script setup lang="ts">
// Admin: one user's saves (ADR 0064, ADR 0065). The user's games are listed without an unlock. **Open saves…** opens
// a modal that says the access is logged and lasts 15 minutes, and asks for `<username>/<game display name>`; its
// button stays disabled until the text matches exactly. After the unlock the page lists every snapshot of the game
// (the trash included, marked), their file lists and Download zip, with the time left. When the time runs out, or the
// server says the unlock has ended, the page goes back to the dialog.
import { EmptyState, ModalDialog } from '@gtt/ui/components'
import HardDriveIcon from '@gtt/ui/icons/hard-drive.svg?component'
import LockIcon from '@gtt/ui/icons/lock.svg?component'
import { useRoute } from '@gtt/ui/router'
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import type { AdminUserGame, AdminUserGames, Snapshot } from '../../api/bindings'
import { type ApiError, isApiError } from '../../api/client'
import { getAdminUserGames, listAdminSnapshotPage, unlockSaves } from '../../api/endpoints'
import AdminNav from '../../components/AdminNav.vue'
import AdminSnapshotRow from '../../components/AdminSnapshotRow.vue'
import PageHeading from '../../components/PageHeading.vue'
import StatusMessage from '../../components/StatusMessage.vue'
import TextField from '../../components/TextField.vue'
import { formatBytes, formatDateTime } from '../../format'
import { describeError } from '../../messages'
import type { routes } from '../../routes'
import NotFoundPage from '../NotFoundPage.vue'

const route = useRoute<typeof routes>()
const userId = (route.params as { id?: string }).id ?? ''

const data = ref<AdminUserGames | null>(null)
const loadError = ref<string | null>(null)
const missing = ref(false)
const status = ref<string | null>(null)

/** The game whose dialog is open. */
const asking = ref<AdminUserGame | null>(null)
const typed = ref('')
const unlocking = ref(false)
const dialogError = ref<string | null>(null)

/** The game whose saves are open, and when the unlock ends (ms since the epoch). */
const viewing = ref<{ game: AdminUserGame; expiresAt: number } | null>(null)
const snapshots = ref<Snapshot[]>([])
const nextBefore = ref<string | null>(null)
const loadingSnapshots = ref(false)
const listError = ref<string | null>(null)

const now = ref(Date.now())
let ticker: ReturnType<typeof setInterval> | null = null

const expected = computed(() =>
  data.value && asking.value ? `${data.value.username}/${asking.value.display_name}` : '',
)
const matches = computed(() => expected.value !== '' && typed.value === expected.value)
const secondsLeft = computed(() =>
  viewing.value ? Math.max(0, Math.ceil((viewing.value.expiresAt - now.value) / 1000)) : 0,
)
const timeLeft = computed(() => {
  const s = secondsLeft.value
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`
})

/** The live unlock of a game, from the list: its end in ms, or `null`. */
function liveUntil(game: AdminUserGame): number | null {
  if (game.unlock_expires_at === null) return null
  const end = Date.parse(game.unlock_expires_at)
  return end > Date.now() ? end : null
}

async function load(): Promise<void> {
  try {
    data.value = await getAdminUserGames(userId)
    loadError.value = null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    if (thrown.code === 'not_found') missing.value = true
    else loadError.value = describeError(thrown)
  }
}

function ask(game: AdminUserGame): void {
  asking.value = game
  typed.value = ''
  dialogError.value = null
}

async function cancel(): Promise<void> {
  const id = asking.value?.id
  asking.value = null
  await nextTick()
  if (id) document.getElementById(`open-${id}`)?.focus()
}

function stopTicker(): void {
  if (ticker !== null) clearInterval(ticker)
  ticker = null
}

function startTicker(): void {
  stopTicker()
  now.value = Date.now()
  ticker = setInterval(() => {
    now.value = Date.now()
    if (viewing.value && now.value >= viewing.value.expiresAt) void expire()
  }, 1000)
}

/** The unlock has ended: back to the dialog of the same game. */
async function expire(): Promise<void> {
  const game = viewing.value?.game
  stopTicker()
  viewing.value = null
  snapshots.value = []
  if (!game) return
  setUnlock(game.id, null)
  status.value = `The access to the saves of ${game.display_name} has ended. Type the confirmation again to open them for another 15 minutes.`
  ask(game)
}

function setUnlock(gameId: string, expiresAt: string | null): void {
  if (!data.value) return
  data.value = {
    ...data.value,
    user_games: data.value.user_games.map((g) =>
      g.id === gameId ? { ...g, unlock_expires_at: expiresAt } : g,
    ),
  }
}

async function onFailed(error: ApiError): Promise<void> {
  if (error.code === 'admin.unlock_required') await expire()
  else listError.value = describeError(error)
}

async function loadSnapshots(more = false): Promise<void> {
  const current = viewing.value
  if (!current || loadingSnapshots.value) return
  loadingSnapshots.value = true
  listError.value = null
  try {
    const page = await listAdminSnapshotPage(current.game.id, more ? nextBefore.value : null)
    snapshots.value = more ? [...snapshots.value, ...page.snapshots] : page.snapshots
    nextBefore.value = page.next_before ?? null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    loadingSnapshots.value = false
    await onFailed(thrown)
    return
  }
  loadingSnapshots.value = false
}

async function view(game: AdminUserGame, expiresAt: number): Promise<void> {
  asking.value = null
  viewing.value = { game, expiresAt }
  snapshots.value = []
  nextBefore.value = null
  startTicker()
  await loadSnapshots()
}

async function unlock(): Promise<void> {
  const game = asking.value
  if (!game || !matches.value || unlocking.value) return
  unlocking.value = true
  dialogError.value = null
  status.value = null
  try {
    const answer = await unlockSaves(game.id, { confirmation: typed.value })
    setUnlock(game.id, answer.expires_at)
    await view(game, Date.parse(answer.expires_at))
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    dialogError.value = describeError(thrown)
  } finally {
    unlocking.value = false
  }
}

async function open(game: AdminUserGame): Promise<void> {
  status.value = null
  const until = liveUntil(game)
  if (until === null) ask(game)
  else await view(game, until)
}

async function close(): Promise<void> {
  const id = viewing.value?.game.id
  stopTicker()
  viewing.value = null
  snapshots.value = []
  await nextTick()
  if (id) document.getElementById(`open-${id}`)?.focus()
}

onMounted(load)
onBeforeUnmount(stopTicker)
</script>

<template>
  <NotFoundPage v-if="missing" />
  <section v-else class="page">
    <PageHeading>Saves of {{ data?.username ?? 'a user' }}</PageHeading>
    <AdminNav />
    <p v-if="loadError" class="alert" role="alert">
      {{ loadError }} <button type="button" class="btn btn--quiet" @click="load">Try again</button>
    </p>
    <StatusMessage :message="status" />
    <p v-if="data === null && !loadError" class="muted">Loading…</p>

    <section v-if="data" class="panel" aria-labelledby="games-title">
      <h2 id="games-title">Games</h2>
      <p class="muted">
        Names and sizes need no unlock. To see the snapshots of a game, open its saves: each opening
        and each download is written to the audit log.
      </p>
      <EmptyState
        v-if="data.user_games.length === 0"
        :icon="HardDriveIcon"
        title="This user has no games."
      />
      <div v-else class="table-wrap">
        <table class="table table--stack">
          <caption class="visually-hidden">
            Games of
            {{ data.username }}
          </caption>
          <thead>
            <tr>
              <th scope="col">Game</th>
              <th scope="col">Snapshots</th>
              <th scope="col">In the trash</th>
              <th scope="col">Size</th>
              <th scope="col">Newest snapshot</th>
              <th scope="col"><span class="visually-hidden">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="game in data.user_games" :key="game.id">
              <td>
                <strong>{{ game.display_name }}</strong>
              </td>
              <td data-label="Snapshots">{{ game.snapshot_count }}</td>
              <td data-label="In the trash">{{ game.trashed_snapshot_count }}</td>
              <td class="nowrap" data-label="Size">{{ formatBytes(game.total_bytes) }}</td>
              <td class="nowrap" data-label="Newest">
                {{ game.latest_snapshot_at ? formatDateTime(game.latest_snapshot_at) : '—' }}
              </td>
              <td class="table__actions">
                <button
                  :id="`open-${game.id}`"
                  type="button"
                  class="btn btn--quiet"
                  :aria-label="`Open the saves of ${game.display_name}`"
                  @click="open(game)"
                >
                  Open saves…
                </button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>

    <ModalDialog
      v-if="data && asking"
      :key="asking.id"
      :title="`Open the saves of ${asking.display_name}`"
      :icon="LockIcon"
      :busy="unlocking"
      @close="cancel"
    >
      <p>
        Opening another user's saves is written to the audit log, with your account, and so is each
        zip you download. The access lasts 15 minutes.
      </p>
      <p>To confirm, type <code class="confirm-text">{{ expected }}</code></p>
      <form id="unlock-form" class="form" novalidate @submit.prevent="unlock">
        <TextField
          v-model="typed"
          label="Confirmation"
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
          data-autofocus
          :error="dialogError"
        />
      </form>
      <template #actions>
        <button type="button" class="btn btn--quiet" :disabled="unlocking" @click="cancel">
          Cancel
        </button>
        <button type="submit" form="unlock-form" class="btn" :disabled="!matches || unlocking">
          Open saves
        </button>
      </template>
    </ModalDialog>

    <section v-if="viewing" class="panel" aria-labelledby="snapshots-title">
      <div class="panel-head">
        <h2 id="snapshots-title">Snapshots of {{ viewing.game.display_name }}</h2>
        <div class="time-left">
          <span role="timer" aria-live="off">Time left: {{ timeLeft }}</span>
          <button type="button" class="btn btn--quiet" @click="close">Close</button>
        </div>
      </div>
      <p v-if="listError" class="alert" role="alert">{{ listError }}</p>
      <p v-if="loadingSnapshots && snapshots.length === 0" class="muted">Loading…</p>
      <EmptyState
        v-else-if="snapshots.length === 0 && !listError"
        :icon="HardDriveIcon"
        title="This game has no snapshots."
      />
      <div v-else-if="snapshots.length > 0" class="table-wrap">
        <table class="table table--stack">
          <caption class="visually-hidden">
            Snapshots of
            {{ viewing.game.display_name
            }}, newest first, the trash included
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
          <AdminSnapshotRow
            v-for="snapshot in snapshots"
            :key="snapshot.id"
            :snapshot="snapshot"
            @failed="onFailed"
          />
        </table>
      </div>
      <button
        v-if="nextBefore !== null"
        type="button"
        class="btn btn--quiet load-more"
        :disabled="loadingSnapshots"
        @click="loadSnapshots(true)"
      >
        Load more
      </button>
    </section>
  </section>
</template>

<style scoped>
.time-left {
  display: flex;
  align-items: center;
  gap: 1rem;
  font-variant-numeric: tabular-nums;
}
</style>
