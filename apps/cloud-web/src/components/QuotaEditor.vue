<script setup lang="ts">
// A user's storage use and quota in the admin list (ADR 0064, ADR 0065). The quota is entered in GiB (decimals are
// fine); the **Unlimited** box sends `null`. Save stays off until the draft differs from the stored quota.
import { computed, ref, useId, watch } from 'vue'
import type { UserStorage } from '../api/bindings'
import { isApiError } from '../api/client'
import { setQuota } from '../api/endpoints'
import { formatBytes } from '../format'
import { describeError, fieldMessage } from '../messages'

const props = defineProps<{ storage: UserStorage }>()
const emit = defineEmits<{ saved: [storage: UserStorage] }>()

const GIB = 1024 ** 3
const id = useId()

const isUnlimited = (bytes: number | null | undefined): boolean =>
  bytes === null || bytes === undefined

const draftOf = (bytes: number | null | undefined): string =>
  bytes === null || bytes === undefined ? '' : String(Math.round((bytes / GIB) * 1000) / 1000)

const unlimited = ref(isUnlimited(props.storage.quota_bytes))
const gib = ref(draftOf(props.storage.quota_bytes))
const busy = ref(false)
const error = ref<string | null>(null)
const fieldError = ref<string | null>(null)
const status = ref<string | null>(null)

watch(
  () => props.storage.quota_bytes,
  (bytes) => {
    unlimited.value = isUnlimited(bytes)
    gib.value = draftOf(bytes)
  },
)

const changed = computed(
  () =>
    unlimited.value !== isUnlimited(props.storage.quota_bytes) ||
    (!unlimited.value && gib.value.trim() !== draftOf(props.storage.quota_bytes)),
)

async function save(): Promise<void> {
  if (busy.value) return
  error.value = fieldError.value = status.value = null
  let bytes: number | null = null
  if (!unlimited.value) {
    const text = gib.value.trim()
    const value = /^\d+(\.\d+)?$/.test(text) ? Number(text) : Number.NaN
    bytes = Math.round(value * GIB)
    if (!Number.isFinite(bytes) || bytes > Number.MAX_SAFE_INTEGER) {
      fieldError.value = 'Enter the quota in GiB, like 5 or 2.5, or tick Unlimited.'
      return
    }
  }
  busy.value = true
  try {
    emit('saved', await setQuota(props.storage.user_id, { quota_bytes: bytes }))
    status.value = bytes === null ? 'The quota is now unlimited.' : 'The quota was saved.'
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    const code = thrown.details?.quota_bytes
    if (code) fieldError.value = fieldMessage('quota_bytes', code)
    else error.value = describeError(thrown)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <div class="quota">
    <p class="muted">
      Storage: {{ formatBytes(storage.used_bytes) }} used,
      {{ formatBytes(storage.reserved_bytes) }} reserved · {{ storage.snapshot_count }} snapshots,
      {{ storage.trashed_snapshot_count }} in the trash
    </p>
    <form class="quota__form" novalidate @submit.prevent="save">
      <label :for="`${id}-gib`">Quota of {{ storage.username }} (GiB)</label>
      <input
        :id="`${id}-gib`"
        v-model="gib"
        class="input quota__input"
        type="text"
        inputmode="decimal"
        :disabled="unlimited || busy"
        :aria-invalid="fieldError ? 'true' : undefined"
      />
      <input :id="`${id}-unlimited`" v-model="unlimited" type="checkbox" :disabled="busy" />
      <label :for="`${id}-unlimited`">Unlimited for {{ storage.username }}</label>
      <button type="submit" class="btn btn--quiet" :disabled="busy || !changed">Save quota</button>
    </form>
    <p v-if="fieldError" class="field__error" role="alert">{{ fieldError }}</p>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <div role="status">
      <p v-if="status" class="notice">{{ status }}</p>
    </div>
  </div>
</template>

<style scoped>
.quota__form {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.quota__input {
  width: 8rem;
}
</style>
