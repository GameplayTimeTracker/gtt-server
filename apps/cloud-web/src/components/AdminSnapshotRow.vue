<script setup lang="ts">
// One snapshot of another user's game, on the admin save access page (ADR 0065): its facts, a "Trash" mark, a file
// list that opens on demand, and Download zip. Read-only: an admin cannot delete or restore another user's
// snapshots (ADR 0064). The zip is a plain link, so the browser saves the stream itself; the server writes an audit
// entry for each download.
import { ref } from 'vue'
import type { Snapshot, SnapshotManifestFile } from '../api/bindings'
import { type ApiError, isApiError } from '../api/client'
import { adminArchiveUrl, getAdminSnapshot } from '../api/endpoints'
import { formatBytes, formatDateTime, triggerLabel } from '../format'
import { describeError } from '../messages'

const props = defineProps<{ snapshot: Snapshot }>()
const emit = defineEmits<{
  /** A request failed in a way the page handles, such as an unlock that has ended. */
  failed: [error: ApiError]
}>()

const open = ref(false)
const files = ref<SnapshotManifestFile[] | null>(null)
const error = ref<string | null>(null)

const when = (): string => formatDateTime(props.snapshot.created_at)

async function toggle(): Promise<void> {
  open.value = !open.value
  if (!open.value || files.value !== null) return
  error.value = null
  try {
    files.value = (await getAdminSnapshot(props.snapshot.id)).files
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    open.value = false
    if (thrown.code === 'admin.unlock_required') emit('failed', thrown)
    else error.value = describeError(thrown)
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
          :aria-label="`${open ? 'Hide' : 'Show'} the files of the snapshot of ${when()}`"
          @click="toggle"
        >
          {{ when() }}
        </button>
        <span v-if="snapshot.deleted_at" class="tag">In the trash</span>
        <span v-if="snapshot.kept" class="tag">Kept</span>
      </td>
      <td>{{ triggerLabel(snapshot.trigger) }}</td>
      <td>{{ snapshot.device_name ?? 'Deleted device' }}</td>
      <td>{{ snapshot.file_count }}</td>
      <td>{{ formatBytes(snapshot.total_size) }}</td>
      <td>
        <a
          class="btn btn--quiet"
          :href="adminArchiveUrl(snapshot.id)"
          download
          :aria-label="`Download zip of the snapshot of ${when()}`"
        >
          Download zip
        </a>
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
