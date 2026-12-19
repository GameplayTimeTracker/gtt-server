<script setup lang="ts">
// One snapshot of a game: its facts, a file list that opens on demand, Download zip and Delete with a confirmation
// step in the row. Delete moves the snapshot to the trash (ADR 0062). The zip is a plain link, so the browser saves
// the stream itself (ADR 0065).
import { ref } from 'vue'
import { isApiError } from '../api/client'
import { archiveUrl, deleteSnapshot, getSnapshot } from '../api/endpoints'
import type { Snapshot, SnapshotManifestFile } from '../api/bindings'
import { formatBytes, formatDateTime, triggerLabel } from '../format'
import { describeError } from '../messages'

const props = defineProps<{ snapshot: Snapshot }>()
const emit = defineEmits<{
  /** The snapshot moved to the trash. */
  deleted: [snapshot: Snapshot]
}>()

const open = ref(false)
const files = ref<SnapshotManifestFile[] | null>(null)
const confirming = ref(false)
const busy = ref(false)
const error = ref<string | null>(null)

async function toggle(): Promise<void> {
  open.value = !open.value
  if (!open.value || files.value !== null) return
  error.value = null
  try {
    files.value = (await getSnapshot(props.snapshot.id)).files
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
    open.value = false
  }
}

async function remove(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = null
  try {
    await deleteSnapshot(props.snapshot.id)
    emit('deleted', props.snapshot)
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
    confirming.value = false
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <tbody class="snapshot">
    <tr>
      <td>
        <button
          type="button"
          class="btn btn--quiet"
          :aria-expanded="open"
          :aria-label="`${open ? 'Hide' : 'Show'} the files of the snapshot of ${formatDateTime(snapshot.created_at)}`"
          @click="toggle"
        >
          {{ formatDateTime(snapshot.created_at) }}
        </button>
        <span v-if="snapshot.kept" class="tag">Kept</span>
      </td>
      <td>{{ triggerLabel(snapshot.trigger) }}</td>
      <td>{{ snapshot.device_name ?? 'Deleted device' }}</td>
      <td>{{ snapshot.file_count }}</td>
      <td>{{ formatBytes(snapshot.total_size) }}</td>
      <td class="snapshot__actions">
        <a
          class="btn btn--quiet"
          :href="archiveUrl(snapshot.id)"
          download
          :aria-label="`Download zip of the snapshot of ${formatDateTime(snapshot.created_at)}`"
        >
          Download zip
        </a>
        <button
          v-if="!confirming"
          type="button"
          class="btn btn--negative"
          :aria-label="`Delete the snapshot of ${formatDateTime(snapshot.created_at)}`"
          @click="confirming = true"
        >
          Delete
        </button>
      </td>
    </tr>
    <tr v-if="confirming">
      <td colspan="6">
        <div
          class="snapshot__confirm"
          role="group"
          :aria-label="`Delete the snapshot of ${formatDateTime(snapshot.created_at)}?`"
        >
          <p>
            Delete the snapshot of {{ formatDateTime(snapshot.created_at) }}? It moves to the trash.
            You can restore it from there until the server purges it.
          </p>
          <button type="button" class="btn btn--negative" :disabled="busy" @click="remove">
            Yes, move to the trash
          </button>
          <button type="button" class="btn btn--quiet" :disabled="busy" @click="confirming = false">
            Keep
          </button>
        </div>
      </td>
    </tr>
    <tr v-if="open && files !== null">
      <td colspan="6">
        <p v-if="files.length === 0" class="muted">This snapshot has no files.</p>
        <ul v-else class="snapshot__files">
          <li v-for="file in files" :key="file.path">
            <span class="snapshot__path">{{ file.path }}</span>
            <span class="muted">{{ formatBytes(file.size) }}</span>
          </li>
        </ul>
      </td>
    </tr>
    <tr v-if="error">
      <td colspan="6">
        <p class="alert" role="alert">{{ error }}</p>
      </td>
    </tr>
  </tbody>
</template>

<style scoped>
.snapshot {
  border-bottom: 1px solid var(--color-border);
}

.snapshot td {
  padding: 0.375rem 0.75rem;
  vertical-align: middle;
}

.snapshot__actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
}

.snapshot__confirm {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.snapshot__confirm p {
  flex-basis: 100%;
  margin: 0;
}

.snapshot__files {
  display: flex;
  flex-direction: column;
  gap: 0.25rem;
  margin: 0;
  padding: 0;
  list-style: none;
}

.snapshot__files li {
  display: flex;
  justify-content: space-between;
  gap: 1rem;
}

.snapshot__path {
  overflow-wrap: anywhere;
}
</style>
