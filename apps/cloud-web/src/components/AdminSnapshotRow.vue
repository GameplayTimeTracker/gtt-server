<script setup lang="ts">
// One snapshot of another user's game, on the admin save access page (ADR 0065): its facts, a "Trash" mark, a file
// list that opens on demand, and Download zip. Read-only: an admin cannot delete or restore another user's
// snapshots (ADR 0064). The zip is a plain link, so the browser saves the stream itself; the server writes an audit
// entry for each download.
import { IconButton } from '@gtt/ui/components'
import ChevronIcon from '@gtt/ui/icons/chevron-down.svg?component'
import DownloadIcon from '@gtt/ui/icons/download.svg?component'
import { computed, ref } from 'vue'
import type { Snapshot, SnapshotManifestFile } from '../api/bindings'
import { type ApiError, isApiError } from '../api/client'
import { adminArchiveUrl, getAdminSnapshot } from '../api/endpoints'
import { formatBytes, formatDateTime, triggerLabel } from '../format'
import { describeError } from '../messages'
import SnapshotFiles from './SnapshotFiles.vue'

const props = defineProps<{ snapshot: Snapshot }>()
const emit = defineEmits<{
  /** A request failed in a way the page handles, such as an unlock that has ended. */
  failed: [error: ApiError]
}>()

const open = ref(false)
const files = ref<SnapshotManifestFile[] | null>(null)
const error = ref<string | null>(null)

const when = computed(() => formatDateTime(props.snapshot.created_at))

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
          class="disclosure"
          :aria-expanded="open"
          :aria-label="`${open ? 'Hide' : 'Show'} the files of the snapshot of ${when}`"
          @click="toggle"
        >
          {{ when }}
          <ChevronIcon class="icon" aria-hidden="true" />
        </button>
      </td>
      <td data-label="Trigger">{{ triggerLabel(snapshot.trigger) }}</td>
      <td data-label="Device">{{ snapshot.device_name ?? 'Deleted device' }}</td>
      <td data-label="Files">{{ snapshot.file_count }}</td>
      <td class="nowrap" data-label="Size">{{ formatBytes(snapshot.total_size) }}</td>
      <td class="nowrap">
        <span v-if="snapshot.deleted_at" class="tag">In the trash</span>
        <span v-if="snapshot.kept" class="tag">Kept</span>
      </td>
      <td class="table__actions tooltip-end">
        <IconButton
          :label="`Download zip of the snapshot of ${when}`"
          :icon="DownloadIcon"
          :href="adminArchiveUrl(snapshot.id)"
          download=""
        />
      </td>
    </tr>
    <tr v-if="open && files !== null">
      <td colspan="7"><SnapshotFiles :files="files" /></td>
    </tr>
    <tr v-if="error">
      <td colspan="7">
        <p class="alert" role="alert">{{ error }}</p>
      </td>
    </tr>
  </tbody>
</template>
