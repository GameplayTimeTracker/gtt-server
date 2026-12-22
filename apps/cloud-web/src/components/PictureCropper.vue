<script setup lang="ts">
// The crop step of the picture upload (ADR 0087). The chosen file shows in an `<img>` from an object URL, never as
// markup, so an SVG runs no script in the page. A square frame sits on it: the user drags it (mouse, touch, pen),
// drags its corner to resize it, or uses the keyboard: the arrow keys move it and Shift with the arrow keys
// resizes it. A round preview shows what the avatar will look like. Save emits the square in the image's own pixels
// (`naturalWidth` and `naturalHeight`); the server clamps it again. A picture without a size (an SVG without one) has
// no pixels to crop by: Save then emits `null`, and the server takes the centred square.
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { dragCorner, initialSquare, moveSquare, resizeSquare, type Square } from '../picture'

const props = defineProps<{ file: File; busy: boolean; error: string | null }>()
const emit = defineEmits<{ save: [square: Square | null]; cancel: [] }>()

const PREVIEW = 96
const url = URL.createObjectURL(props.file)
onBeforeUnmount(() => URL.revokeObjectURL(url))

const image = ref<HTMLImageElement | null>(null)
const frame = ref<HTMLElement | null>(null)
const natural = ref<{ width: number; height: number } | null>(null)
const square = ref<Square | null>(null)
const unreadable = ref(false)

function onLoad(): void {
  const el = image.value
  const width = el?.naturalWidth ?? 0
  const height = el?.naturalHeight ?? 0
  if (width < 1 || height < 1) {
    // An SVG without a size has no pixels to crop by.
    unreadable.value = true
    return
  }
  natural.value = { width, height }
  square.value = initialSquare(width, height)
  frame.value?.focus()
}

/** The step of the keyboard: about 2 % of the short side, at least one pixel. */
const step = computed(() =>
  natural.value
    ? Math.max(1, Math.round(Math.min(natural.value.width, natural.value.height) / 50))
    : 1,
)

function update(next: (s: Square, width: number, height: number) => Square): void {
  if (!natural.value || !square.value) return
  square.value = next(square.value, natural.value.width, natural.value.height)
}

function onKeydown(event: KeyboardEvent): void {
  const direction: Record<string, [number, number]> = {
    ArrowLeft: [-1, 0],
    ArrowRight: [1, 0],
    ArrowUp: [0, -1],
    ArrowDown: [0, 1],
  }
  const d = direction[event.key]
  if (!d) return
  event.preventDefault()
  event.stopPropagation()
  if (event.shiftKey) {
    // Right and up grow, left and down shrink.
    const grow = d[0] - d[1]
    update((s, w, h) => resizeSquare(s, grow * step.value, w, h))
  } else {
    update((s, w, h) => moveSquare(s, d[0] * step.value, d[1] * step.value, w, h))
  }
}

// Dragging. The pointer moves in screen pixels; the square is in image pixels.
let drag: { mode: 'move' | 'resize'; x: number; y: number; start: Square } | null = null

function begin(event: PointerEvent, mode: 'move' | 'resize'): void {
  if (!square.value || event.button > 0) return
  event.preventDefault()
  event.stopPropagation()
  frame.value?.focus()
  ;(event.currentTarget as HTMLElement).setPointerCapture?.(event.pointerId)
  drag = { mode, x: event.clientX, y: event.clientY, start: square.value }
}

function onMove(event: PointerEvent): void {
  if (!drag || !natural.value) return
  const shown = image.value?.getBoundingClientRect().width || natural.value.width
  const scale = natural.value.width / shown
  const dx = (event.clientX - drag.x) * scale
  const dy = (event.clientY - drag.y) * scale
  const start = drag.start
  if (drag.mode === 'move') {
    update((_s, w, h) => moveSquare(start, dx, dy, w, h))
  } else {
    // The corner follows the pointer on the longer of the two axes.
    update((_s, w, h) => dragCorner(start, Math.max(dx, dy), w, h))
  }
}

function end(): void {
  drag = null
}

const percent = (value: number, whole: number): string => `${(value / whole) * 100}%`
const frameStyle = computed(() => {
  const n = natural.value
  const s = square.value
  if (!n || !s) return { display: 'none' }
  return {
    left: percent(s.x, n.width),
    top: percent(s.y, n.height),
    width: percent(s.size, n.width),
    height: percent(s.size, n.height),
  }
})
const previewStyle = computed(() => {
  const n = natural.value
  const s = square.value
  if (!n || !s) return {}
  const k = PREVIEW / s.size
  return {
    width: `${n.width * k}px`,
    height: `${n.height * k}px`,
    left: `${-s.x * k}px`,
    top: `${-s.y * k}px`,
  }
})
const summary = computed(() =>
  square.value
    ? `Square of ${square.value.size} by ${square.value.size} pixels at ${square.value.x}, ${square.value.y}.`
    : '',
)

onMounted(() => {
  // A cached image can be complete before the listener is there.
  if (image.value?.complete && image.value.naturalWidth > 0) onLoad()
})
</script>

<template>
  <section
    class="dialog crop"
    role="dialog"
    aria-labelledby="crop-title"
    aria-describedby="crop-help"
    @keydown.esc="emit('cancel')"
  >
    <h3 id="crop-title">Crop your picture</h3>
    <p id="crop-help" class="muted">
      Move the square with the mouse, your finger or the arrow keys. Make it bigger or smaller by
      dragging its corner, or with Shift and the arrow keys.
    </p>
    <p v-if="unreadable" class="alert" role="alert">
      This browser cannot show the picture. Save uses the centre of the picture, or Cancel and
      choose another file.
    </p>
    <div class="crop__body">
      <div class="crop__stage">
        <img
          ref="image"
          class="crop__image"
          :src="url"
          alt="The picture you chose"
          draggable="false"
          @load="onLoad"
          @error="unreadable = true"
        />
        <div
          ref="frame"
          class="crop__frame crop-shade"
          :style="frameStyle"
          tabindex="0"
          role="group"
          aria-label="Crop square. The arrow keys move it. Shift and the arrow keys resize it."
          @keydown="onKeydown"
          @pointerdown="begin($event, 'move')"
          @pointermove="onMove"
          @pointerup="end"
          @pointercancel="end"
        >
          <span
            class="crop__handle"
            aria-hidden="true"
            @pointerdown="begin($event, 'resize')"
            @pointermove="onMove"
            @pointerup="end"
            @pointercancel="end"
          ></span>
        </div>
      </div>
      <div class="crop__side">
        <div class="crop__preview" aria-hidden="true">
          <img v-if="square" class="crop__preview-image" :src="url" alt="" :style="previewStyle" />
        </div>
        <p class="muted" role="status">{{ summary }}</p>
      </div>
    </div>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <div class="form-actions">
      <button
        type="button"
        class="btn"
        :disabled="busy || (!square && !unreadable)"
        @click="emit('save', square)"
      >
        Save
      </button>
      <button type="button" class="btn btn--quiet" :disabled="busy" @click="emit('cancel')">
        Cancel
      </button>
    </div>
  </section>
</template>

<style scoped>
.dialog {
  padding: 1rem;
  border: 2px solid var(--color-border);
  border-radius: var(--radius-md);
}

.crop__body {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 1rem;
  margin: 0.75rem 0;
}

.crop__stage {
  position: relative;
  display: inline-block;
  max-width: 100%;
  overflow: hidden;
  line-height: 0;
}

.crop__image {
  display: block;
  max-width: 100%;
  max-height: 60vh;
  user-select: none;
}

.crop__frame {
  --crop-shade-edge: 3px;
  position: absolute;
  box-sizing: border-box;
  border: 3px solid var(--color-focus-ring);
  outline: 1px solid var(--color-background);
  outline-offset: -3px;
  cursor: move;
  touch-action: none;
}

.crop__frame:focus-visible {
  outline: 3px solid var(--color-background);
  outline-offset: 1px;
}

.crop__handle {
  position: absolute;
  right: -3px;
  bottom: -3px;
  width: 1.25rem;
  height: 1.25rem;
  border: 2px solid var(--color-background);
  background: var(--color-focus-ring);
  cursor: nwse-resize;
  touch-action: none;
}

.crop__side {
  display: flex;
  flex-direction: column;
  gap: 0.5rem;
}

.crop__preview {
  position: relative;
  width: 96px;
  height: 96px;
  overflow: hidden;
  border: 1px solid var(--color-text-muted);
  border-radius: 50%;
}

.crop__preview-image {
  position: absolute;
  max-width: none;
}
</style>
