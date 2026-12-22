<script setup lang="ts">
// A table of sessions: the start in the browser's local time, the duration, the source, the visibility and the
// device. The game column shows only when the sessions are of several games. Read-only.
import type { SessionListItem } from '../api/bindings'
import { formatDateTime, formatDuration, secondsBetween } from '../format'

defineProps<{
  sessions: readonly SessionListItem[]
  /** Game names by user game ID. */
  gameNames?: ReadonlyMap<string, string>
  /** Device names by device ID. */
  deviceNames: ReadonlyMap<string, string>
}>()

const SOURCES = {
  tracked: 'Tracked',
  manual: 'Manual',
  imported: 'Imported',
} as const

const sourceText = (source: string): string => (SOURCES as Record<string, string>)[source] ?? source
const visibilityText = (visibility: string): string =>
  visibility.charAt(0).toUpperCase() + visibility.slice(1).replace(/_/g, ' ')
</script>

<template>
  <div class="table-wrap">
    <table class="table table--stack">
      <caption class="visually-hidden">
        Sessions, newest first
      </caption>
      <thead>
        <tr>
          <th v-if="gameNames" scope="col">Game</th>
          <th scope="col">Started</th>
          <th scope="col">Duration</th>
          <th scope="col">Source</th>
          <th scope="col">Visibility</th>
          <th scope="col">Device</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="session in sessions" :key="session.id">
          <td v-if="gameNames">
            <RouterLink class="name-link" to="game" :params="{ id: session.user_game_id }">
              {{ gameNames.get(session.user_game_id) ?? 'Unknown game' }}
            </RouterLink>
          </td>
          <td class="nowrap" data-label="Started">{{ formatDateTime(session.started_at) }}</td>
          <td class="nowrap" data-label="Duration">
            {{ formatDuration(secondsBetween(session.started_at, session.ended_at)) }}
          </td>
          <td data-label="Source">{{ sourceText(session.source) }}</td>
          <td data-label="Visibility">{{ visibilityText(session.visibility) }}</td>
          <td data-label="Device">
            {{ session.device_id ? (deviceNames.get(session.device_id) ?? 'Unknown device') : '—' }}
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
