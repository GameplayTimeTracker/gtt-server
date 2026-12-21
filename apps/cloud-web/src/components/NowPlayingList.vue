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
        <UserAvatar :name="publicName(entry.user)" :avatar="entry.user.avatar" />
        <RouterLink to="user" :params="{ id: entry.user.id }">{{
          publicName(entry.user)
        }}</RouterLink>
      </template>
      <GameIcon :sgdb-id="entry.game.sgdb_id" />
      <span class="now-playing__game">{{ entry.game.name }}</span>
      <span class="muted now-playing__time">{{ playedFor(entry.started_at) }}</span>
    </li>
  </ul>
</template>

<style scoped>
.now-playing__game {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
  font-weight: 600;
}

.now-playing__time {
  white-space: nowrap;
}
</style>
