<script setup lang="ts">
// One picture of the history (ADR 0083, ADR 0093): the picture, when it was uploaded, Use this picture and Delete. The
// current one has the shared tick and green outline. At a phone's width the row shows the picture and the date, and
// its chevron shows the buttons.
import { IconButton } from '@gtt/ui/components'
import CheckIcon from '@gtt/ui/icons/check.svg?component'
import ChevronIcon from '@gtt/ui/icons/chevron-down.svg?component'
import TrashIcon from '@gtt/ui/icons/trash.svg?component'
import { computed, ref, useId } from 'vue'
import type { ProfilePicture } from '../api/bindings'
import { formatDateTime } from '../format'
import UserAvatar from './UserAvatar.vue'

const props = defineProps<{
  picture: ProfilePicture
  /** The place in the list, from 1. It names the buttons. */
  number: number
  name: string
  current: boolean
  busy: boolean
}>()
const emit = defineEmits<{ use: []; delete: [] }>()

const id = useId()
const open = ref(false)
const when = computed(() => formatDateTime(props.picture.created_at))
</script>

<template>
  <li class="row picture-row">
    <span class="picture-row__thumb" :class="{ 'picture-row__thumb--current': current }">
      <UserAvatar :name="name" :avatar="picture.id" :size="48" />
      <span v-if="current" class="picture-thumb__tick" aria-hidden="true">
        <CheckIcon class="icon" />
      </span>
    </span>
    <span class="picture-row__when">
      {{ when }}<span v-if="current" class="visually-hidden"> (current picture)</span>
    </span>
    <button
      type="button"
      class="icon-btn picture-row__toggle"
      :aria-label="`Picture from ${when}`"
      :aria-expanded="open"
      :aria-controls="id"
      @click="open = !open"
    >
      <ChevronIcon class="icon" aria-hidden="true" />
    </button>
    <span
      :id="id"
      class="picture-row__actions tooltip-end"
      :class="{ 'picture-row__actions--open': open }"
    >
      <button
        v-if="!current"
        type="button"
        class="btn btn--quiet"
        :disabled="busy"
        :aria-label="`Use picture ${number}`"
        @click="emit('use')"
      >
        Use this picture
      </button>
      <IconButton
        :label="`Delete picture ${number}`"
        :icon="TrashIcon"
        variant="quiet"
        :disabled="busy"
        @click="emit('delete')"
      />
    </span>
  </li>
</template>

<style scoped>
.picture-row {
  flex-wrap: wrap;
}

.picture-row__thumb {
  position: relative;
  display: inline-flex;
  border: 2px solid transparent;
  border-radius: 50%;
}

/* The mark of `.picture-thumb`, which is a button on the desktop. Here the row has its own buttons. */
.picture-row__thumb--current {
  border-color: var(--color-button-positive);
}

.picture-row__when {
  flex: 1;
}

.picture-row__toggle {
  display: none;
}

.picture-row__toggle .icon {
  transition: transform calc(120ms * var(--motion-scale));
}

.picture-row__toggle[aria-expanded='true'] .icon {
  transform: rotate(180deg);
}

.picture-row__actions {
  display: inline-flex;
  gap: 0.5rem;
}

@media (max-width: 47.99rem) {
  .picture-row__toggle {
    display: inline-flex;
  }

  .picture-row__actions {
    display: none;
  }

  .picture-row__actions--open {
    display: flex;
    flex-basis: 100%;
  }
}
</style>
