<script setup lang="ts">
// The public profile of a user (ADR 0078): the name, the time on the server, now playing, the totals of the week and
// of all time with their breakdown, and the identified games. An unknown or hidden user is `404`, shown as the
// not-found page. On the caller's own profile, a notice says when others cannot see it.
import { useRoute } from '@gtt/ui/router'
import { computed, onMounted, ref, watch } from 'vue'
import type { PublicProfile } from '../api/bindings'
import { isApiError } from '../api/client'
import { getPublicProfile } from '../api/endpoints'
import GameIcon from '../components/GameIcon.vue'
import NowPlayingList from '../components/NowPlayingList.vue'
import PageHeading from '../components/PageHeading.vue'
import SourceTotal from '../components/SourceTotal.vue'
import UserAvatar from '../components/UserAvatar.vue'
import { usePresenceFeed } from '../composables/usePresenceFeed'
import { formatDay, localDay, publicName } from '../format'
import { describeError } from '../messages'
import type { routes } from '../routes'
import { sessionState } from '../stores/session'
import NotFoundPage from './NotFoundPage.vue'

const route = useRoute<typeof routes>()
const userId = computed(() => (route.params as { id?: string }).id ?? '')

const profile = ref<PublicProfile | null>(null)
const error = ref<string | null>(null)
const missing = ref(false)
const { entries: live, ready } = usePresenceFeed()
let generation = 0

const name = computed(() => (profile.value ? publicName(profile.value.user) : 'Player'))
const own = computed(() => profile.value?.user.id === sessionState.user?.id)
const memberSince = computed(() =>
  profile.value ? formatDay(localDay(new Date(profile.value.member_since))) : '',
)
// The stream has the newer list once it has sent one.
const nowPlaying = computed(() =>
  !profile.value
    ? []
    : ready.value
      ? live.value.filter((entry) => entry.user.id === profile.value?.user.id)
      : profile.value.now_playing,
)

async function load(): Promise<void> {
  const mine = ++generation
  profile.value = null
  error.value = null
  missing.value = false
  try {
    const found = await getPublicProfile(userId.value)
    if (mine === generation) profile.value = found
  } catch (thrown) {
    if (mine !== generation) return
    if (!isApiError(thrown)) throw thrown
    if (thrown.code === 'not_found') missing.value = true
    else error.value = describeError(thrown)
  }
}

onMounted(load)
watch(userId, load)
</script>

<template>
  <NotFoundPage v-if="missing" />
  <section v-else class="page">
    <PageHeading>{{ name }}</PageHeading>
    <p v-if="error" class="alert" role="alert">
      {{ error }} <button type="button" class="btn btn--quiet" @click="load">Try again</button>
    </p>
    <p v-else-if="profile === null" class="muted">Loading…</p>

    <template v-if="profile">
      <div class="who">
        <UserAvatar :name="name" :avatar="profile.user.avatar" :size="64" />
        <span class="muted">
          @{{ profile.user.username }} · Member since {{ memberSince }}
          <span v-if="own" class="tag">You</span>
        </span>
      </div>

      <p v-if="own && !profile.visible_to_others" class="notice">
        Other people cannot see this profile, because your default visibility is private. Change it
        on the <RouterLink to="privacy">privacy page</RouterLink>.
      </p>

      <section class="panel" aria-labelledby="now-title">
        <h2 id="now-title">Now playing</h2>
        <p v-if="nowPlaying.length === 0" class="muted">Not playing right now.</p>
        <NowPlayingList v-else :entries="nowPlaying" hide-player />
      </section>

      <section class="panel" aria-labelledby="totals-title">
        <h2 id="totals-title">Time played</h2>
        <dl class="facts">
          <dt>Last 7 days</dt>
          <dd>
            <SourceTotal
              :seconds="profile.totals.week.total_seconds"
              :sources="profile.totals.week.sources"
            />
          </dd>
          <dt>All time</dt>
          <dd>
            <SourceTotal
              :seconds="profile.totals.all_time.total_seconds"
              :sources="profile.totals.all_time.sources"
            />
          </dd>
        </dl>
      </section>

      <section class="panel" aria-labelledby="games-title">
        <h2 id="games-title">Games</h2>
        <p v-if="profile.games.length === 0" class="muted">No games with public time yet.</p>
        <div v-else class="table-wrap">
          <table class="table">
            <caption class="visually-hidden">
              Games of
              {{ name }}
            </caption>
            <thead>
              <tr>
                <th scope="col">Game</th>
                <th scope="col">Last 7 days</th>
                <th scope="col">All time</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="game in profile.games" :key="game.game.game_id">
                <td>
                  <span class="game-cell"
                    ><GameIcon :sgdb-id="game.game.sgdb_id" :size="24" />{{ game.game.name }}</span
                  >
                </td>
                <td>
                  <SourceTotal :seconds="game.week.total_seconds" :sources="game.week.sources" />
                </td>
                <td>
                  <SourceTotal
                    :seconds="game.all_time.total_seconds"
                    :sources="game.all_time.sources"
                  />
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
.game-cell {
  display: inline-flex;
  align-items: center;
  gap: 0.5rem;
}

.who {
  display: flex;
  align-items: center;
  gap: 0.75rem;
}

.facts {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 0.25rem 1rem;
  margin: 0;
}

.facts dt {
  color: var(--color-text-muted);
}

.facts dd {
  margin: 0;
}

.table-wrap {
  overflow-x: auto;
}

.table {
  width: 100%;
  border-collapse: collapse;
}

.table th,
.table td {
  padding: 0.5rem 0.75rem;
  text-align: left;
}

.table th {
  border-bottom: 1px solid var(--color-text-muted);
  font-weight: 600;
}
</style>
