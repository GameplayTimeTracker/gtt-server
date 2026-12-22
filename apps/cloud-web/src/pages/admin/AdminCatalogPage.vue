<script setup lang="ts">
// Admin: the catalog and its merge (ADR 0085, ADR 0087). The list has a search box and "Unverified only", in pages.
// "Merge into…" on a row picks the source; the same list then picks the target. The page reads the preview and shows
// a modal that names both games and each folded user. "Merge" is the only button that writes.
import { ConfirmDialog, EmptyState } from '@gtt/ui/components'
import GamepadIcon from '@gtt/ui/icons/gamepad.svg?component'
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { CatalogGame, CatalogMergePreview } from '../../api/bindings'
import { isApiError } from '../../api/client'
import { getMergePreview, listCatalogPage, mergeGames } from '../../api/endpoints'
import AdminNav from '../../components/AdminNav.vue'
import PageHeading from '../../components/PageHeading.vue'
import StatusMessage from '../../components/StatusMessage.vue'
import TextField from '../../components/TextField.vue'
import { counted } from '../../format'
import { describeError } from '../../messages'

const SEARCH_DELAY_MS = 300

const search = ref('')
const unverified = ref(false)
const games = ref<CatalogGame[] | null>(null)
const nextAfter = ref<string | null>(null)
const loadingMore = ref(false)
const error = ref<string | null>(null)
const status = ref<string | null>(null)

/** The game that is picked to be merged away, while the admin picks the target. */
const source = ref<CatalogGame | null>(null)
const preview = ref<CatalogMergePreview | null>(null)
const dialogError = ref<string | null>(null)
const merging = ref(false)

let timer: ReturnType<typeof setTimeout> | null = null
/** Each load takes a number; an answer that is not the latest is dropped. */
let generation = 0

async function load(): Promise<void> {
  const mine = ++generation
  loadingMore.value = false
  try {
    const page = await listCatalogPage({ q: search.value.trim(), unverified: unverified.value })
    if (mine !== generation) return
    games.value = page.games
    nextAfter.value = page.next_after ?? null
    error.value = null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    if (mine !== generation) return
    error.value = describeError(thrown)
  }
}

async function loadMore(): Promise<void> {
  if (nextAfter.value === null || loadingMore.value) return
  const mine = generation
  loadingMore.value = true
  error.value = null
  try {
    const page = await listCatalogPage({
      q: search.value.trim(),
      unverified: unverified.value,
      after: nextAfter.value,
    })
    if (mine !== generation) return
    games.value = [...(games.value ?? []), ...page.games]
    nextAfter.value = page.next_after ?? null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    if (mine === generation) error.value = describeError(thrown)
  } finally {
    if (mine === generation) loadingMore.value = false
  }
}

function clearTimer(): void {
  if (timer !== null) clearTimeout(timer)
  timer = null
}

watch(search, () => {
  clearTimer()
  timer = setTimeout(() => void load(), SEARCH_DELAY_MS)
})
watch(unverified, () => {
  clearTimer()
  void load()
})

function pick(game: CatalogGame): void {
  status.value = null
  source.value = game
}

async function cancelPick(): Promise<void> {
  const id = source.value?.id
  source.value = null
  error.value = null
  await nextTick()
  if (id) document.getElementById(`merge-${id}`)?.focus()
}

/** The target is chosen: read the preview, then ask. */
async function choose(target: CatalogGame): Promise<void> {
  const from = source.value
  if (!from) return
  error.value = null
  try {
    preview.value = await getMergePreview(from.id, target.id)
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
    return
  }
  dialogError.value = null
}

async function merge(): Promise<void> {
  const current = preview.value
  if (!current || merging.value) return
  merging.value = true
  dialogError.value = null
  try {
    const result = await mergeGames(current.from.id, current.into.id)
    status.value = `${current.from.name} was merged into ${current.into.name}: ${counted(result.user_games_moved, 'user game')} moved, ${result.user_games_folded} folded, ${counted(result.external_ids_moved, 'external ID')} moved.`
    preview.value = null
    source.value = null
    await load()
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    dialogError.value = describeError(thrown)
  } finally {
    merging.value = false
  }
}

onMounted(load)
onBeforeUnmount(clearTimer)
</script>

<template>
  <section class="page">
    <PageHeading>Catalog</PageHeading>
    <AdminNav />
    <StatusMessage :message="status" />
    <p v-if="error" class="alert" role="alert">{{ error }}</p>

    <section class="panel" aria-label="Games of the catalog">
      <form class="filters" novalidate @submit.prevent="load">
        <TextField
          v-model="search"
          class="filters__search"
          label="Search games"
          type="text"
          autocomplete="off"
        />
        <div class="filters__switch">
          <input
            id="unverified-only"
            v-model="unverified"
            type="checkbox"
            role="switch"
            class="switch"
          />
          <label for="unverified-only">Unverified only</label>
        </div>
      </form>

      <div v-if="source && !preview" class="notice pick">
        <p role="status">Pick the game to merge <strong>{{ source.name }}</strong> into.</p>
        <button type="button" class="btn btn--quiet" @click="cancelPick">Cancel</button>
      </div>

      <p v-if="games === null && !error" class="muted">Loading…</p>
      <EmptyState
        v-else-if="games && games.length === 0"
        :icon="GamepadIcon"
        title="No games match."
      />
      <div v-else-if="games" class="table-wrap">
        <table class="table table--stack">
          <caption class="visually-hidden">
            Catalog games, by name
          </caption>
          <thead>
            <tr>
              <th scope="col">Name</th>
              <th scope="col">Year</th>
              <th scope="col">SGDB IDs</th>
              <th scope="col">Verified</th>
              <th scope="col">Players</th>
              <th scope="col"><span class="visually-hidden">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="game in games" :key="game.id">
              <td>
                <strong>{{ game.name }}</strong>
                <span v-if="game.id === source?.id" class="muted"> (to be merged)</span>
              </td>
              <td data-label="Year">{{ game.release_year ?? '—' }}</td>
              <td data-label="SGDB IDs">
                {{ game.sgdb_ids.length > 0 ? game.sgdb_ids.join(', ') : '—' }}
              </td>
              <td class="nowrap" data-label="Verified">
                {{ game.verified ? 'Verified' : 'Not verified' }}
              </td>
              <td data-label="Players">{{ game.user_game_count }}</td>
              <td class="table__actions">
                <button
                  v-if="source === null"
                  :id="`merge-${game.id}`"
                  type="button"
                  class="btn btn--quiet"
                  :aria-label="`Merge ${game.name} into…`"
                  @click="pick(game)"
                >
                  Merge into…
                </button>
                <button
                  v-else-if="game.id !== source.id"
                  :id="`pick-${game.id}`"
                  type="button"
                  class="btn btn--quiet"
                  :aria-label="`Merge ${source.name} into ${game.name}`"
                  @click="choose(game)"
                >
                  Merge into this
                </button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <button
        v-if="nextAfter !== null"
        type="button"
        class="btn btn--quiet load-more"
        :disabled="loadingMore"
        @click="loadMore"
      >
        Load more
      </button>
    </section>

    <ConfirmDialog
      v-if="preview"
      :title="`Merge ${preview.from.name} into ${preview.into.name}`"
      confirm-label="Merge"
      :icon="GamepadIcon"
      negative
      :busy="merging"
      :error="dialogError"
      @confirm="merge"
      @cancel="preview = null"
    >
      <p>
        <strong>{{ preview.from.name }}</strong> is merged into
        <strong>{{ preview.into.name }}</strong>, which keeps its own name, year and verification.
        {{ counted(preview.user_games_moved, 'user game') }}
        {{ preview.user_games_moved === 1 ? 'moves' : 'move' }} to {{ preview.into.name }}.
      </p>
      <template v-if="preview.folds.length > 0">
        <p>These users have a game of each. The two are folded into one:</p>
        <ul class="folds">
          <li v-for="fold in preview.folds" :key="fold.user_id">
            {{ fold.username }}: the game <strong>{{ fold.kept_display_name }}</strong> stays, the
            game <strong>{{ fold.folded_display_name }}</strong> is folded into it.
          </li>
        </ul>
      </template>
      <p v-else>No user has a game of each, so nothing is folded.</p>
      <p>
        The merge cannot be undone. Afterwards the retention rules may move snapshots of a folded
        game to the trash.
      </p>
    </ConfirmDialog>
  </section>
</template>

<style scoped>
.filters {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: 0.75rem 1.5rem;
}

.filters__search {
  flex: 1 1 16rem;
}

.filters__switch {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  min-height: 2.5rem;
}

.pick {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
}

.folds {
  margin: 0;
  padding-left: 1.25rem;
}
</style>
