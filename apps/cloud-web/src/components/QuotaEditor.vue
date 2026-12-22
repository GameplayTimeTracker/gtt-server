<script setup lang="ts">
// A user's storage use and quota in the admin list (ADR 0064, ADR 0065). The quota is entered in GiB (decimals are
// fine); the **Unlimited** switch sends `null`. Save stays off until the draft differs from the stored quota.
import { computed, ref, useId, watch } from 'vue'
import type { UserStorage } from '../api/bindings'
import { isApiError } from '../api/client'
import { setQuota } from '../api/endpoints'
import { counted, formatBytes } from '../format'
import { describeError, fieldMessage } from '../messages'
import StatusMessage from './StatusMessage.vue'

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
      fieldError.value = 'Enter the quota in GiB, like 5 or 2.5, or turn on Unlimited.'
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
  <form class="field" novalidate @submit.prevent="save">
    <label class="field__label" :for="`${id}-gib`"
      >Quota<span class="visually-hidden"> of {{ storage.username }}</span> (GiB)</label
    >
    <div class="quota__row">
      <input
        :id="`${id}-gib`"
        v-model="gib"
        class="input quota__input"
        type="text"
        inputmode="decimal"
        :disabled="unlimited || busy"
        :aria-invalid="fieldError ? 'true' : undefined"
      />
      <input
        :id="`${id}-unlimited`"
        v-model="unlimited"
        type="checkbox"
        role="switch"
        class="switch"
        :disabled="busy"
      />
      <label :for="`${id}-unlimited`"
        >Unlimited<span class="visually-hidden"> for {{ storage.username }}</span></label
      >
      <button type="submit" class="btn btn--quiet quota__save" :disabled="busy || !changed">
        Save quota
      </button>
    </div>
    <p class="field__hint">
      {{ formatBytes(storage.used_bytes) }} used, {{ formatBytes(storage.reserved_bytes) }} reserved
      · {{ counted(storage.snapshot_count, 'snapshot') }}, {{ storage.trashed_snapshot_count }} in
      the trash
    </p>
    <p v-if="fieldError" class="field__error" role="alert">{{ fieldError }}</p>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <StatusMessage :message="status" />
  </form>
</template>

<style scoped>
.quota__row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.quota__input {
  flex: 1;
  min-width: 5rem;
}

.quota__save {
  margin-left: 0.5rem;
}

@media (max-width: 47.99rem) {
  .quota__save {
    margin-left: 0;
  }
}
</style>
