<script setup lang="ts">
// The Picture section of the profile page (ADR 0083, ADR 0087): the current picture, an upload with a crop step, the
// removal of the current picture, and the history of up to 5 pictures with Use this picture and Delete. Every
// answer of the server is the whole list, so the section shows what the server says. The session store gets the new
// current picture, so the header changes too.
import { ConfirmDialog, IconButton } from '@gtt/ui/components'
import TrashIcon from '@gtt/ui/icons/trash.svg?component'
import { computed, onMounted, ref } from 'vue'
import type { ProfilePicture, ProfilePictures } from '../api/bindings'
import { isApiError, type ApiError } from '../api/client'
import {
  deletePicture,
  getMyPictures,
  removeCurrentPicture,
  selectPicture,
  uploadPicture,
} from '../api/endpoints'
import { publicName } from '../format'
import { describeError } from '../messages'
import {
  PICTURE_ACCEPT,
  PICTURE_HISTORY_MAX,
  pictureContentType,
  refusePicture,
  type Square,
} from '../picture'
import { serverInfoState } from '../stores/serverInfo'
import { sessionState, setAvatar } from '../stores/session'
import PictureCropper from './PictureCropper.vue'
import PictureRow from './PictureRow.vue'
import StatusMessage from './StatusMessage.vue'
import UserAvatar from './UserAvatar.vue'

const pictures = ref<ProfilePictures | null>(null)
const loadError = ref<string | null>(null)
const error = ref<string | null>(null)
const status = ref<string | null>(null)
const busy = ref(false)
const picking = ref<File | null>(null)
const cropError = ref<string | null>(null)
const confirming = ref<ProfilePicture | null>(null)
const removing = ref(false)
const input = ref<HTMLInputElement | null>(null)

const enabled = computed(() => serverInfoState.info?.pictures === true)
const name = computed(() => (sessionState.user ? publicName(sessionState.user) : ''))
const list = computed(() => pictures.value?.pictures ?? [])
const current = computed(() => pictures.value?.current ?? null)
const full = computed(() => list.value.length >= PICTURE_HISTORY_MAX)

function sentence(thrown: ApiError): string {
  // The 413 of a picture says what the limit is.
  return thrown.code === 'request.too_large'
    ? 'The file is too large. Use a picture of at most 10 MiB.'
    : describeError(thrown)
}

function take(answer: ProfilePictures): void {
  pictures.value = answer
  setAvatar(answer.current ?? null)
}

async function load(): Promise<void> {
  loadError.value = null
  try {
    take(await getMyPictures())
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    loadError.value = sentence(thrown)
  }
}

onMounted(() => {
  if (enabled.value) void load()
})

/** Runs one write; the answer replaces the list. */
async function act(task: () => Promise<ProfilePictures>, done: string): Promise<boolean> {
  if (busy.value) return false
  busy.value = true
  error.value = null
  status.value = null
  try {
    take(await task())
    status.value = done
    return true
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = sentence(thrown)
    return false
  } finally {
    busy.value = false
  }
}

function onFile(event: Event): void {
  const target = event.target as HTMLInputElement
  const file = target.files?.[0]
  // The same file can be chosen again after a refusal.
  target.value = ''
  if (!file) return
  error.value = null
  status.value = null
  const refusal = refusePicture(file)
  if (refusal) {
    error.value = refusal
    return
  }
  cropError.value = null
  picking.value = file
}

async function save(square: Square | null): Promise<void> {
  const file = picking.value
  const type = file ? pictureContentType(file.name) : null
  if (!file || !type || busy.value) return
  busy.value = true
  cropError.value = null
  try {
    take(await uploadPicture(file, type, square))
    picking.value = null
    status.value = 'Your picture was saved.'
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    cropError.value = sentence(thrown)
  } finally {
    busy.value = false
  }
}

async function remove(): Promise<void> {
  await act(removeCurrentPicture, 'Your picture was removed.')
  removing.value = false
}
const use = (picture: ProfilePicture) =>
  act(() => selectPicture(picture.id), 'This picture is now your picture.')

async function confirmDelete(): Promise<void> {
  const picture = confirming.value
  if (!picture) return
  const wasCurrent = picture.id === current.value
  await act(
    () => deletePicture(picture.id),
    wasCurrent ? 'The picture was deleted. You have no picture now.' : 'The picture was deleted.',
  )
  confirming.value = null
}
</script>

<template>
  <section v-if="enabled" class="panel" aria-labelledby="picture-title">
    <h2 id="picture-title">Picture</h2>
    <p v-if="loadError" class="alert" role="alert">
      {{ loadError }} <button type="button" class="btn btn--quiet" @click="load">Try again</button>
    </p>
    <p v-else-if="pictures === null" class="muted">Loading…</p>
    <template v-else>
      <!-- The picture, and its buttons in a column beside it, as on the desktop (ADR 0093). -->
      <div class="picture__current">
        <UserAvatar :name="name" :avatar="current" :size="96" />
        <div class="picture__actions">
          <input
            ref="input"
            type="file"
            class="visually-hidden"
            :accept="PICTURE_ACCEPT"
            tabindex="-1"
            aria-hidden="true"
            @change="onFile"
          />
          <button type="button" class="btn" :disabled="busy" @click="input?.click()">
            Upload a picture…
          </button>
          <IconButton
            v-if="current"
            label="Remove picture"
            :icon="TrashIcon"
            variant="quiet"
            :disabled="busy"
            @click="removing = true"
          />
        </div>
      </div>
      <p v-if="!current" class="muted">You have no picture. Your initials show instead.</p>
      <p class="field__hint">A JPEG, PNG, WebP or SVG file of at most 10 MiB.</p>
      <p v-if="error" class="alert" role="alert">{{ error }}</p>
      <StatusMessage :message="status" />

      <PictureCropper
        v-if="picking"
        :file="picking"
        :busy="busy"
        :error="cropError"
        @save="save"
        @cancel="picking = null"
      />

      <template v-if="list.length > 0">
        <h3 id="history-title">Your pictures</h3>
        <ul class="rows" aria-labelledby="history-title">
          <PictureRow
            v-for="(picture, index) in list"
            :key="picture.id"
            :picture="picture"
            :number="index + 1"
            :name="name"
            :current="picture.id === current"
            :busy="busy"
            @use="use(picture)"
            @delete="confirming = picture"
          />
        </ul>
        <p class="field__hint">
          Pictures are kept up to {{ PICTURE_HISTORY_MAX }}.
          <template v-if="full">
            You have {{ PICTURE_HISTORY_MAX }}: the next upload deletes the oldest picture that is
            not your current one.
          </template>
          <template v-else>
            At {{ PICTURE_HISTORY_MAX }}, the next upload deletes the oldest picture that is not
            your current one.
          </template>
        </p>
      </template>

      <ConfirmDialog
        v-if="removing"
        title="Remove your picture?"
        confirm-label="Remove picture"
        :icon="TrashIcon"
        negative
        :busy="busy"
        @confirm="remove"
        @cancel="removing = false"
      >
        <p>Your initials show instead. The picture stays in your history.</p>
      </ConfirmDialog>
      <ConfirmDialog
        v-if="confirming"
        title="Delete this picture?"
        confirm-label="Delete picture"
        :icon="TrashIcon"
        negative
        :busy="busy"
        @confirm="confirmDelete"
        @cancel="confirming = null"
      >
        <p>
          The picture is deleted for good.
          <template v-if="confirming.id === current">
            It is your current picture, so you have no picture after this, and your initials show
            instead.
          </template>
        </p>
      </ConfirmDialog>
    </template>
  </section>
</template>

<style scoped>
.picture__current {
  display: flex;
  align-items: center;
  gap: 1rem;
}

.picture__actions {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 0.5rem;
}
</style>
