<script setup lang="ts">
// Admin: the status of the SGDB proxy (ADR 0084, ADR 0087). The numbers of the answer cache and the image cache are
// the server's; the counters are those of the replica that answered, since its start. Refresh reads them again.
import RefreshIcon from '@gtt/ui/icons/refresh.svg?component'
import { onMounted, ref } from 'vue'
import type { SgdbStatus } from '../../api/bindings'
import { isApiError } from '../../api/client'
import { getAdminSgdb } from '../../api/endpoints'
import AdminNav from '../../components/AdminNav.vue'
import PageHeading from '../../components/PageHeading.vue'
import { formatBytes, formatDateTime } from '../../format'
import { describeError } from '../../messages'

const status = ref<SgdbStatus | null>(null)
const error = ref<string | null>(null)
const busy = ref(false)

async function load(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = null
  try {
    status.value = await getAdminSgdb()
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  } finally {
    busy.value = false
  }
}

const when = (value: string | null): string => (value ? formatDateTime(value) : 'Never')

onMounted(load)
</script>

<template>
  <section class="page">
    <div class="page-head">
      <PageHeading>SGDB</PageHeading>
      <div class="page-head__actions">
        <button type="button" class="btn btn--quiet" :disabled="busy" @click="load">
          <RefreshIcon class="icon" aria-hidden="true" />
          Refresh
        </button>
      </div>
    </div>
    <AdminNav />
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <p v-else-if="status === null" class="muted">Loading…</p>
    <div v-if="status" class="cards">
      <section class="panel" aria-labelledby="sgdb-key-title">
        <h2 id="sgdb-key-title">Proxy</h2>
        <dl class="facts">
          <dt>API key</dt>
          <dd>{{ status.key_set ? 'Set' : 'Not set' }}</dd>
        </dl>
        <p v-if="!status.key_set" class="muted">
          Without an API key the server shows no SGDB images and finds no SGDB IDs.
        </p>
      </section>

      <section class="panel" aria-labelledby="sgdb-cache-title">
        <h2 id="sgdb-cache-title">Answer cache</h2>
        <dl class="facts">
          <dt>Searches</dt>
          <dd>{{ status.cache.search }}</dd>
          <dt>Games</dt>
          <dd>{{ status.cache.game }}</dd>
          <dt>Asset lists</dt>
          <dd>{{ status.cache.assets }}</dd>
          <dt>Unknown IDs</dt>
          <dd>{{ status.cache.not_found }}</dd>
        </dl>
      </section>

      <section class="panel" aria-labelledby="sgdb-images-title">
        <h2 id="sgdb-images-title">Image cache</h2>
        <dl class="facts">
          <dt>Files</dt>
          <dd>{{ status.images.files }}</dd>
          <dt>Size</dt>
          <dd>{{ formatBytes(status.images.bytes) }}</dd>
          <dt>Limit</dt>
          <dd>{{ formatBytes(status.images.cap_bytes) }}</dd>
          <dt>Oldest use</dt>
          <dd>{{ when(status.images.oldest_used_at) }}</dd>
        </dl>
      </section>

      <section class="panel" aria-labelledby="sgdb-replica-title">
        <h2 id="sgdb-replica-title">This replica</h2>
        <p class="muted">
          These counters are of the replica that answered, since its start. With several replicas
          each one has its own.
        </p>
        <dl class="facts">
          <dt>Requests to SGDB</dt>
          <dd>{{ status.replica.upstream_requests }}</dd>
          <dt>Failed requests</dt>
          <dd>{{ status.replica.upstream_failures }}</dd>
          <dt>Refused as busy</dt>
          <dd>{{ status.replica.busy_refusals }}</dd>
          <dt>Last failure</dt>
          <dd>{{ when(status.replica.last_failure_at) }}</dd>
        </dl>
      </section>

      <section class="panel" aria-labelledby="sgdb-catalog-title">
        <h2 id="sgdb-catalog-title">Catalog</h2>
        <dl class="facts">
          <dt>Verified games</dt>
          <dd>{{ status.verified_games }}</dd>
          <dt>Unverified games</dt>
          <dd>{{ status.unverified_games }}</dd>
        </dl>
      </section>
    </div>
  </section>
</template>

<style scoped>
/* Small panels side by side, so the page is not one long column of short lists. */
.cards {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(18rem, 100%), 1fr));
  gap: 1.5rem;
}
</style>
