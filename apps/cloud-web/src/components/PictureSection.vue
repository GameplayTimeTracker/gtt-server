<script setup lang="ts">
// The Picture section of the profile page (ADR 0083, ADR 0087): the current picture, an upload with a crop step, the
// removal of the current picture, and the history of up to 5 pictures with Use this picture and Delete. Every
// answer of the server is the whole list, so the section shows what the server says. The session store gets the new
// current picture, so the header changes too.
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
import { formatDateTime, publicName } from '../format'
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

const remove = () => act(removeCurrentPicture, 'Your picture was removed.')
const use = (picture: ProfilePicture) =>
  act(() => selectPicture(picture.id), 'This picture is now your picture.')

async function confirmDelete(): Promise<void> {
  const picture = confirming.value
  if (!picture) return
  const wasCurrent = picture.id === current.value
  if (
    await act(
      () => deletePicture(picture.id),
      wasCurrent ? 'The picture was deleted. You have no picture now.' : 'The picture was deleted.',
    )
  ) {
    confirming.value = null
  }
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
      <div class="picture__current">
        <UserAvatar :name="name" :avatar="current" :size="128" />
        <p class="muted">
          {{
            current ? 'This is your picture.' : 'You have no picture. Your initials show instead.'
          }}
        </p>
      </div>
      <div class="form-actions">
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
        <button
          v-if="current"
          type="button"
          class="btn btn--quiet"
          :disabled="busy"
          @click="remove"
        >
          Remove picture
        </button>
      </div>
      <p class="muted">A JPEG, PNG, WebP or SVG file of at most 10 MiB.</p>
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
          <li v-for="(picture, index) in list" :key="picture.id" class="row picture__row">
            <UserAvatar :name="name" :avatar="picture.id" :size="48" />
            <span class="picture__when">
              {{ formatDateTime(picture.created_at) }}
              <span v-if="picture.id === current" class="tag">Current</span>
            </span>
            <button
              v-if="picture.id !== current"
              type="button"
              class="btn btn--quiet"
              :disabled="busy"
              :aria-label="`Use picture ${index + 1}`"
              @click="use(picture)"
            >
              Use this picture
            </button>
            <button
              type="button"
              class="btn btn--quiet"
              :disabled="busy"
              :aria-label="`Delete picture ${index + 1}`"
              @click="confirming = picture"
            >
              Delete
            </button>
          </li>
        </ul>
        <p class="muted">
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

      <section
        v-if="confirming"
        class="dialog"
        role="dialog"
        aria-labelledby="delete-picture-title"
        @keydown.esc="confirming = null"
      >
        <h3 id="delete-picture-title">Delete this picture?</h3>
        <p>
          The picture is deleted for good.
          <template v-if="confirming.id === current">
            It is your current picture, so you have no picture after this, and your initials show
            instead.
          </template>
        </p>
        <div class="form-actions">
          <button type="button" class="btn btn--negative" :disabled="busy" @click="confirmDelete">
            Delete picture
          </button>
          <button type="button" class="btn btn--quiet" :disabled="busy" @click="confirming = null">
            Cancel
          </button>
        </div>
      </section>
    </template>
  </section>
</template>

<style scoped>
.picture__current {
  display: flex;
  align-items: center;
  gap: 1rem;
}

.picture__when {
  flex: 1;
}

.dialog {
  padding: 1rem;
  border: 2px solid var(--color-border);
  border-radius: var(--radius-md);
}
</style>
