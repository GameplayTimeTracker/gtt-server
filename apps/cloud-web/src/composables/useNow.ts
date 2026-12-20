// The current time in ms, updated every second, for text that ticks (time played so far). It stops with the scope.
import { onScopeDispose, ref, type Ref } from 'vue'

export function useNow(): Ref<number> {
  const now = ref(Date.now())
  const timer = setInterval(() => (now.value = Date.now()), 1000)
  onScopeDispose(() => clearInterval(timer))
  return now
}
