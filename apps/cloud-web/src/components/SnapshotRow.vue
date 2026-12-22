<script setup lang="ts">
// One snapshot of a game: its facts, a file list that opens on demand, Download zip and Delete with a confirmation
// in a modal. Delete moves the snapshot to the trash (ADR 0062). The zip is a plain link, so the browser saves
// the stream itself (ADR 0065).
import { ConfirmDialog, IconButton } from '@gtt/ui/components'
import ChevronIcon from '@gtt/ui/icons/chevron-down.svg?component'
import DownloadIcon from '@gtt/ui/icons/download.svg?component'
import TrashIcon from '@gtt/ui/icons/trash.svg?component'
import { computed, ref } from 'vue'
import { isApiError } from '../api/client'
import { archiveUrl, deleteSnapshot, getSnapshot } from '../api/endpoints'
import type { Snapshot, SnapshotManifestFile } from '../api/bindings'
import { formatBytes, formatDateTime, triggerLabel } from '../format'
import { describeError } from '../messages'
import SnapshotFiles from './SnapshotFiles.vue'

const props = defineProps<{ snapshot: Snapshot }>()
const emit = defineEmits<{
  /** The snapshot moved to the trash. */
  deleted: [snapshot: Snapshot]
}>()

const when = computed(() => formatDateTime(props.snapshot.created_at))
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
      <td class="nowrap"><span v-if="snapshot.kept" class="tag">Kept</span></td>
      <td class="table__actions tooltip-end">
        <span class="table__buttons">
          <IconButton
            :label="`Download zip of the snapshot of ${when}`"
            :icon="DownloadIcon"
            :href="archiveUrl(snapshot.id)"
            download=""
          />
          <IconButton
            :label="`Delete the snapshot of ${when}`"
            :icon="TrashIcon"
            @click="confirming = true"
          />
        </span>
        <ConfirmDialog
          v-if="confirming"
          title="Delete this snapshot?"
          confirm-label="Move to the trash"
          :icon="TrashIcon"
          negative
          :busy="busy"
          :error="error"
          @confirm="remove"
          @cancel="confirming = false"
        >
          <p>
            The snapshot of {{ when }} moves to the trash. You can restore it from there until the
            server purges it.
          </p>
        </ConfirmDialog>
      </td>
    </tr>
    <tr v-if="open && files !== null">
      <td colspan="7"><SnapshotFiles :files="files" /></td>
    </tr>
    <tr v-if="error && !confirming">
      <td colspan="7">
        <p class="alert" role="alert">{{ error }}</p>
      </td>
    </tr>
  </tbody>
</template>
