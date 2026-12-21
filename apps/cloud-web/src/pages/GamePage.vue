<script setup lang="ts">
// One game: its totals with the breakdown by source, and its sessions, paged. Read-only (ADR 0048).
import { useRoute } from '@gtt/ui/router'
import { computed, onMounted, ref } from 'vue'
import type { UserGameDetail } from '../api/bindings'
import { isApiError } from '../api/client'
import { getUserGame } from '../api/endpoints'
import GameHero from '../components/GameHero.vue'
import GameIcon from '../components/GameIcon.vue'
import GameStatsPanel from '../components/GameStatsPanel.vue'
import PageHeading from '../components/PageHeading.vue'
import RankingPanel from '../components/RankingPanel.vue'
import SessionTable from '../components/SessionTable.vue'
import { useSessionFeed } from '../composables/useSessionFeed'
import { formatDateTime, formatDuration } from '../format'
import { describeError } from '../messages'
import { VIEW_PUBLIC } from '../guard'
import type { routes } from '../routes'
import { hasPermission, sessionState } from '../stores/session'
import NotFoundPage from './NotFoundPage.vue'

const route = useRoute<typeof routes>()
const gameId = (route.params as { id?: string }).id ?? ''

const detail = ref<UserGameDetail | null>(null)
const error = ref<string | null>(null)
const missing = ref(false)
/** The shared stats and the ranking exist only for an identified game with a verified catalog row. */
const sharedGameId = computed(() => {
  const game = detail.value?.user_game
  const allowed = hasPermission(sessionState.user, VIEW_PUBLIC)
  return allowed && game?.game_id && game.verified ? game.game_id : null
})
const feed = useSessionFeed(() => gameId)

onMounted(async () => {
  try {
    detail.value = await getUserGame(gameId)
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    if (thrown.code === 'not_found') missing.value = true
    else error.value = describeError(thrown)
  }
})
</script>

<template>
  <NotFoundPage v-if="missing" />
  <section v-else class="page">
    <GameHero v-if="detail" :sgdb-id="detail.user_game.sgdb_id" />
    <div class="game-title">
      <GameIcon v-if="detail" :sgdb-id="detail.user_game.sgdb_id" :size="48" />
      <PageHeading>{{ detail?.user_game.display_name ?? 'Game' }}</PageHeading>
    </div>
    <p>
      <RouterLink to="games">All games</RouterLink>
      <template v-if="detail">
        ·
        <RouterLink to="save" :params="{ userGameId: gameId }">Saves of this game</RouterLink>
      </template>
    </p>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <p v-else-if="detail === null" class="muted">Loading…</p>
    <template v-else>
      <section class="panel" aria-labelledby="totals-title">
        <h2 id="totals-title">Time played</h2>
        <p class="total">{{ formatDuration(detail.totals.total_seconds) }}</p>
        <p class="muted">
          {{ detail.user_game.game_id ? 'Identified' : 'Not identified' }} ·
          {{ detail.totals.session_count }} sessions
          <template v-if="detail.totals.last_played">
            · Last played {{ formatDateTime(detail.totals.last_played) }}
          </template>
        </p>
        <dl class="facts">
          <dt>Tracked</dt>
          <dd>{{ formatDuration(detail.totals.sources.tracked) }}</dd>
          <dt>Manual</dt>
          <dd>{{ formatDuration(detail.totals.sources.manual) }}</dd>
          <dt>Imported sessions</dt>
          <dd>{{ formatDuration(detail.totals.sources.imported) }}</dd>
          <dt>Imported offset</dt>
          <dd>{{ formatDuration(detail.totals.sources.offset) }}</dd>
        </dl>
      </section>
    </template>

    <template v-if="sharedGameId">
      <GameStatsPanel :game-id="sharedGameId" />
      <RankingPanel :game-id="sharedGameId" title="Ranking" />
    </template>

    <section class="panel" aria-labelledby="sessions-title">
      <h2 id="sessions-title">Sessions</h2>
      <p v-if="feed.error.value" class="alert" role="alert">{{ feed.error.value }}</p>
      <p v-if="feed.loading.value && !feed.error.value" class="muted">Loading…</p>
      <p v-else-if="feed.sessions.value.length === 0 && !feed.error.value" class="muted">
        This game has no sessions.
      </p>
      <SessionTable
        v-else-if="feed.sessions.value.length > 0"
        :sessions="feed.sessions.value"
        :device-names="feed.deviceNames.value"
      />
      <button
        v-if="feed.hasMore.value"
        type="button"
        class="btn btn--quiet"
        :disabled="feed.loadingMore.value"
        @click="feed.loadMore"
      >
        Load more
      </button>
    </section>
  </section>
</template>

<style scoped>
.game-title {
  display: flex;
  align-items: center;
  gap: 0.75rem;
}

.total {
  margin: 0;
  font-size: 1.5rem;
  font-weight: 700;
}

.facts {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 0.25rem 1rem;
  margin: 0.75rem 0 0;
}

.facts dd {
  margin: 0;
}
</style>
