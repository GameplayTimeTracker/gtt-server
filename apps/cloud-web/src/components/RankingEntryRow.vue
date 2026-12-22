<script setup lang="ts">
// One row of a ranking: the rank (ties share one), the player with the avatar, and the time with its breakdown. The
// caller's own row is marked with a tag and a class. When the ranking is by tracked time, the time is the tracked one.
import type { RankingEntry } from '../api/bindings'
import { publicName } from '../format'
import SourceTotal from './SourceTotal.vue'
import UserAvatar from './UserAvatar.vue'

defineProps<{ entry: RankingEntry; own: boolean; tracked: boolean }>()
</script>

<template>
  <tr :class="{ 'ranking-row--own': own }" :aria-current="own ? 'true' : undefined">
    <td class="ranking-row__rank">{{ entry.rank }}</td>
    <td>
      <span class="ranking-row__player">
        <UserAvatar :name="publicName(entry.user)" :avatar="entry.user.avatar" :size="32" />
        <span class="ranking-row__name">
          <RouterLink class="name-link" to="user" :params="{ id: entry.user.id }">{{
            publicName(entry.user)
          }}</RouterLink>
          <span v-if="own" class="tag">You</span>
        </span>
      </span>
    </td>
    <td class="nowrap">
      <SourceTotal
        :seconds="tracked ? entry.sources.tracked : entry.total_seconds"
        :sources="entry.sources"
      />
    </td>
  </tr>
</template>

<style scoped>
.ranking-row__rank {
  font-variant-numeric: tabular-nums;
}

.ranking-row__player {
  display: flex;
  align-items: center;
  gap: 0.5rem;
}

/* The tag goes under a long name, which breaks between its words first. */
.ranking-row__name {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.125rem 0.5rem;
  min-width: 0;
}

.ranking-row--own {
  background: var(--color-background);
  font-weight: 600;
}
</style>
