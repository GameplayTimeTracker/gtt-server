// The public live sessions, kept current by the one presence stream of the browser (`presence/stream.ts`). The
// stream opens when the first component calls this and closes after the last one unmounts.
import { onScopeDispose, ref, shallowRef, type Ref } from 'vue'
import type { LivePresence } from '../api/bindings'
import { sharedPresenceStream, type PresenceStream } from '../presence/stream'

export function usePresenceFeed(stream: PresenceStream = sharedPresenceStream()): {
  entries: Ref<readonly LivePresence[]>
  /** `false` until the stream or the leader tab has sent the list; a page may show its own read until then. */
  ready: Ref<boolean>
} {
  const entries = shallowRef<readonly LivePresence[]>([])
  const ready = ref(false)
  const stop = stream.subscribe((state) => {
    entries.value = state.entries
    ready.value = state.ready
  })
  onScopeDispose(stop)
  return { entries, ready }
}
