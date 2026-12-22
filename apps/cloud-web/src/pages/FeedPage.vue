<script setup lang="ts">
// Now playing (ADR 0078): the public live sessions, newest start first. The list comes from the one presence stream
// of the browser (`presence/stream.ts`). Until it has sent the first list, the page shows one read of the feed.
import { EmptyState } from '@gtt/ui/components'
import BroadcastIcon from '@gtt/ui/icons/broadcast.svg?component'
import { computed, onMounted, ref } from 'vue'
import type { LivePresence } from '../api/bindings'
import { isApiError } from '../api/client'
import { getPresence } from '../api/endpoints'
import NowPlayingList from '../components/NowPlayingList.vue'
import PageHeading from '../components/PageHeading.vue'
import { usePresenceFeed } from '../composables/usePresenceFeed'
import { describeError } from '../messages'

const { entries: live, ready } = usePresenceFeed()
const first = ref<readonly LivePresence[] | null>(null)
const error = ref<string | null>(null)

const entries = computed(() => (ready.value ? live.value : first.value))

onMounted(async () => {
  try {
    first.value = (await getPresence()).entries
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  }
})
</script>

<template>
  <section class="page">
    <PageHeading>Now playing</PageHeading>
    <p v-if="error && entries === null" class="alert" role="alert">{{ error }}</p>
    <p v-else-if="entries === null" class="muted">Loading…</p>
    <section v-else-if="entries.length === 0" class="panel">
      <EmptyState :icon="BroadcastIcon" title="Nobody is playing right now." />
    </section>
    <NowPlayingList v-else :entries="entries" />
  </section>
</template>
