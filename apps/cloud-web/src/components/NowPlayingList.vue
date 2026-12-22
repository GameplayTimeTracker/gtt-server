<script setup lang="ts">
// Public live sessions: the player (with the avatar, a link to the profile unless `hidePlayer`), the game and the
// time played so far, which ticks. The list comes sorted, newest start first.
import type { LivePresence } from '../api/bindings'
import { useNow } from '../composables/useNow'
import { formatDuration, publicName } from '../format'
import GameIcon from './GameIcon.vue'
import UserAvatar from './UserAvatar.vue'

defineProps<{ entries: readonly LivePresence[]; hidePlayer?: boolean }>()
const now = useNow()
const playedFor = (startedAt: string): string =>
  formatDuration((now.value - Date.parse(startedAt)) / 1000)
</script>

<template>
  <ul class="rows">
    <li v-for="entry in entries" :key="entry.id" class="row now-playing">
      <template v-if="!hidePlayer">
        <UserAvatar
          class="now-playing__avatar"
          :name="publicName(entry.user)"
          :avatar="entry.user.avatar"
          :size="40"
        />
        <RouterLink
          class="name-link now-playing__player"
          to="user"
          :params="{ id: entry.user.id }"
          >{{ publicName(entry.user) }}</RouterLink
        >
      </template>
      <span class="now-playing__what">
        <GameIcon :name="entry.game.name" :sgdb-id="entry.game.sgdb_id" :size="28" />
        <span class="now-playing__game">{{ entry.game.name }}</span>
        <span class="muted now-playing__time">{{ playedFor(entry.started_at) }}</span>
      </span>
    </li>
  </ul>
</template>

<style scoped>
.now-playing__player {
  flex: 0 1 14rem;
}

.now-playing__what {
  display: flex;
  flex: 1;
  align-items: center;
  gap: 0.5rem;
  min-width: 0;
}

.now-playing__game {
  min-width: 0;
  overflow-wrap: anywhere;
}

.now-playing__time {
  margin-left: auto;
  white-space: nowrap;
}

/*
 * At a phone's width the player is on one line and the game on the next. The time follows the game when it fits on
 * that line, and goes under it when it does not (ADR 0093 § 4).
 */
@media (max-width: 47.99rem) {
  .now-playing {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 0.25rem 0.75rem;
  }

  .now-playing__avatar {
    grid-row: 1 / span 2;
    align-self: start;
  }

  .now-playing__what {
    flex-wrap: wrap;
    gap: 0.125rem 0.5rem;
  }

  .now-playing__time {
    margin-left: 0;
  }
}
</style>
