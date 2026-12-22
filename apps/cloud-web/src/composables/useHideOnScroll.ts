// The header leaves the window while the page scrolls down, and comes back with the first scroll up (ADR 0093 § 4).
import { onBeforeUnmount, onMounted, ref, type Ref } from 'vue'

/** A smaller move is a trembling finger, not a direction. */
const THRESHOLD = 8

/** `hidden` for a bar of `height` pixels at the top of the page. `show()` brings it back, such as for the focus. */
export function useHideOnScroll(height = 64): { hidden: Ref<boolean>; show: () => void } {
  const hidden = ref(false)
  let last = 0

  function onScroll(): void {
    // A page that bounces past its end (iOS) reports positions outside the page.
    const bottom = document.documentElement.scrollHeight - window.innerHeight
    const y = Math.max(0, Math.min(window.scrollY, Math.max(0, bottom)))
    if (y <= height) hidden.value = false
    else if (Math.abs(y - last) < THRESHOLD) return
    else hidden.value = y > last
    last = y
  }

  onMounted(() => {
    last = window.scrollY
    window.addEventListener('scroll', onScroll, { passive: true })
  })
  onBeforeUnmount(() => window.removeEventListener('scroll', onScroll))

  function show(): void {
    hidden.value = false
    last = window.scrollY
  }
  return { hidden, show }
}
