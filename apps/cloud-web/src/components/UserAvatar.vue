<script setup lang="ts">
// The avatar of a user (ADR 0087): their current picture from `/api/v1/pictures/{id}/{size}`, or a circle with the
// initials when they have none or the image does not load. The stored sizes are 64, 128, 256 and 512 pixels; the
// smallest one that is at least twice the displayed size is used, so a high-density screen stays sharp. The name is
// always next to the avatar in the page, so the image has an empty `alt` and a screen reader skips it.
import { computed, ref, watch } from 'vue'
import { pictureUrl } from '../api/endpoints'
import { avatarSize, initials } from '../format'

const props = withDefaults(
  defineProps<{
    /** The name that the initials come from. */
    name: string
    /** The ID of the current picture; `null` or missing for none. */
    avatar?: string | null
    /** The displayed width and height, in CSS pixels. */
    size?: number
  }>(),
  { avatar: null, size: 36 },
)

const failed = ref(false)
watch(
  () => props.avatar,
  () => (failed.value = false),
)
const src = computed(() =>
  props.avatar && !failed.value ? pictureUrl(props.avatar, avatarSize(props.size)) : null,
)
const letters = computed(() => initials(props.name))
const box = computed(() => ({
  width: `${props.size}px`,
  height: `${props.size}px`,
  fontSize: `${Math.max(10, Math.round(props.size * 0.4))}px`,
}))
</script>

<template>
  <img
    v-if="src"
    class="avatar avatar--image"
    :src="src"
    :style="box"
    alt=""
    loading="lazy"
    @error="failed = true"
  />
  <span v-else class="avatar" :style="box" aria-hidden="true">{{ letters }}</span>
</template>

<style scoped>
.avatar {
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  border: 1px solid var(--color-text-muted);
  border-radius: 50%;
  background: var(--color-surface);
  color: var(--color-text);
  font-weight: 600;
  box-sizing: border-box;
}

.avatar--image {
  object-fit: cover;
}
</style>
