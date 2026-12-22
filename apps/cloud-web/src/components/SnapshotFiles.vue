<script setup lang="ts">
// The files of a snapshot: an icon of the kind of each file, its path and its size. The user's own saves and the
// admin's view of them show the same list.
import { FileTypeIcon } from '@gtt/ui/components'
import type { SnapshotManifestFile } from '../api/bindings'
import { formatBytes } from '../format'

defineProps<{ files: readonly SnapshotManifestFile[] }>()
</script>

<template>
  <p v-if="files.length === 0" class="muted">This snapshot has no files.</p>
  <ul v-else class="snapshot-files">
    <li v-for="file in files" :key="file.path">
      <FileTypeIcon :path="file.path" />
      <span class="snapshot-files__path">{{ file.path }}</span>
      <span class="muted snapshot-files__size">{{ formatBytes(file.size) }}</span>
    </li>
  </ul>
</template>

<style scoped>
.snapshot-files {
  display: flex;
  flex-direction: column;
  gap: 0.375rem;
  margin: 0;
  padding: 0.5rem 0.75rem 0.75rem;
  border-radius: var(--radius-md);
  background: var(--color-background);
  list-style: none;
}

.snapshot-files li {
  display: flex;
  align-items: center;
  gap: 0.5rem;
}

.snapshot-files__path {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
}

.snapshot-files__size {
  white-space: nowrap;
}
</style>
