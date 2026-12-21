<script setup lang="ts">
// Admin: the audit log (ADR 0086, ADR 0087). The filters (user, from and to days in the browser's time zone, action,
// target type) live in the address, so a filtered view can be linked and reloaded. The entries come newest first, in
// pages. Export CSV is a plain link with the same filters: the browser saves the file.
//
// The router of `@gtt/ui` knows paths, not query strings, so the page reads `location.search` once and writes the
// filters with `history.replaceState`, as `useUrlToken` does.
import { computed, onMounted, ref } from 'vue'
import { AUDIT_ACTIONS, AUDIT_TARGET_TYPES } from '../../api/audit'
import type { AuditEntry, AuditUser } from '../../api/bindings'
import { isApiError } from '../../api/client'
import { type AuditFilters, auditExportUrl, listAuditPage } from '../../api/endpoints'
import AdminNav from '../../components/AdminNav.vue'
import FormField from '../../components/FormField.vue'
import PageHeading from '../../components/PageHeading.vue'
import TextField from '../../components/TextField.vue'
import { formatDateTime } from '../../format'
import { describeError } from '../../messages'

interface Form {
  user: string
  from: string
  to: string
  action: string
  target_type: string
}

const DAY = /^\d{4}-\d{2}-\d{2}$/

/** The form from the address. A value that is not valid is dropped. */
function readUrl(): Form {
  const params = new URLSearchParams(window.location.search)
  const day = (name: string): string => {
    const value = params.get(name) ?? ''
    return DAY.test(value) ? value : ''
  }
  const action = params.get('action') ?? ''
  const targetType = params.get('target_type') ?? ''
  return {
    user: params.get('user') ?? '',
    from: day('from'),
    to: day('to'),
    action: (AUDIT_ACTIONS as readonly string[]).includes(action) ? action : '',
    target_type: (AUDIT_TARGET_TYPES as readonly string[]).includes(targetType) ? targetType : '',
  }
}

/** The start of a local day, as an RFC 3339 instant; `days` moves it. */
function startOfDay(day: string, days = 0): string {
  const [y, m, d] = day.split('-').map(Number) as [number, number, number]
  return new Date(y, m - 1, d + days).toISOString()
}

/** The filters as the server takes them: `to` is the start of the day after the chosen day. */
function toFilters(form: Form): AuditFilters {
  const filters: AuditFilters = {}
  const user = form.user.trim()
  if (user) filters.user = user
  if (form.from) filters.from = startOfDay(form.from)
  if (form.to) filters.to = startOfDay(form.to, 1)
  if (form.action) filters.action = form.action
  if (form.target_type) filters.target_type = form.target_type
  return filters
}

function writeUrl(form: Form): void {
  const params = new URLSearchParams()
  for (const [key, value] of Object.entries(form)) {
    const text = key === 'user' ? value.trim() : value
    if (text) params.set(key, text)
  }
  const search = params.toString()
  // `history.state` stays as it is: the router keeps its position there.
  window.history.replaceState(
    window.history.state,
    '',
    window.location.pathname + (search ? `?${search}` : ''),
  )
}

const form = ref<Form>(readUrl())
/** The filters of the list on the screen. The form can differ until Apply. */
const applied = ref<AuditFilters>(toFilters(form.value))
const entries = ref<AuditEntry[] | null>(null)
const nextBefore = ref<string | null>(null)
const loadingMore = ref(false)
const error = ref<string | null>(null)
let generation = 0

const exportHref = computed(() => auditExportUrl(applied.value))

async function load(): Promise<void> {
  const mine = ++generation
  loadingMore.value = false
  try {
    const page = await listAuditPage(applied.value)
    if (mine !== generation) return
    entries.value = page.entries
    nextBefore.value = page.next_before ?? null
    error.value = null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    if (mine === generation) error.value = describeError(thrown)
  }
}

async function loadMore(): Promise<void> {
  if (nextBefore.value === null || loadingMore.value) return
  const mine = generation
  loadingMore.value = true
  error.value = null
  try {
    const page = await listAuditPage(applied.value, nextBefore.value)
    if (mine !== generation) return
    entries.value = [...(entries.value ?? []), ...page.entries]
    nextBefore.value = page.next_before ?? null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    if (mine === generation) error.value = describeError(thrown)
  } finally {
    if (mine === generation) loadingMore.value = false
  }
}

async function apply(): Promise<void> {
  applied.value = toFilters(form.value)
  writeUrl(form.value)
  await load()
}

async function clear(): Promise<void> {
  form.value = { user: '', from: '', to: '', action: '', target_type: '' }
  await apply()
}

/** A user of an entry: the name, or "deleted user" with the ID for a purged one. */
const userText = (user: AuditUser): string =>
  user.deleted || !user.username ? `deleted user (${user.id})` : user.username

const actorText = (entry: AuditEntry): string => (entry.actor ? userText(entry.actor) : 'system')

function targetText(entry: AuditEntry): string {
  if (entry.target_user) return userText(entry.target_user)
  if (entry.target_type) return `${entry.target_type} ${entry.target_id ?? ''}`.trim()
  return '-'
}

onMounted(load)
</script>

<template>
  <section class="page">
    <PageHeading>Audit log</PageHeading>
    <AdminNav />

    <form class="form filters" novalidate @submit.prevent="apply">
      <TextField
        v-model="form.user"
        label="User"
        hint="A username or a user ID. It matches the actor and the target."
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
      />
      <FormField v-slot="{ id, describedby }" label="From">
        <input
          :id="id"
          v-model="form.from"
          class="input"
          type="date"
          :aria-describedby="describedby"
        />
      </FormField>
      <FormField v-slot="{ id, describedby }" label="To" hint="This day is included.">
        <input
          :id="id"
          v-model="form.to"
          class="input"
          type="date"
          :aria-describedby="describedby"
        />
      </FormField>
      <FormField v-slot="{ id, describedby }" label="Action">
        <select :id="id" v-model="form.action" class="select" :aria-describedby="describedby">
          <option value="">Any</option>
          <option v-for="name in AUDIT_ACTIONS" :key="name" :value="name">{{ name }}</option>
        </select>
      </FormField>
      <FormField v-slot="{ id, describedby }" label="Target type">
        <select :id="id" v-model="form.target_type" class="select" :aria-describedby="describedby">
          <option value="">Any</option>
          <option v-for="name in AUDIT_TARGET_TYPES" :key="name" :value="name">{{ name }}</option>
        </select>
      </FormField>
      <div class="form-actions">
        <button type="submit" class="btn">Apply filters</button>
        <button type="button" class="btn btn--quiet" @click="clear">Clear filters</button>
        <a class="btn btn--quiet" :href="exportHref" download>Export CSV</a>
      </div>
    </form>
    <p class="muted">Days are in this browser's time zone. The newest entries come first.</p>

    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <p v-if="entries === null && !error" class="muted">Loading…</p>
    <p v-else-if="entries && entries.length === 0" class="muted">No entries match.</p>
    <ol v-else-if="entries" class="entries" aria-label="Audit entries, newest first">
      <li v-for="entry in entries" :key="entry.id" class="panel entry">
        <h2 class="entry__title">
          <time :datetime="entry.created_at">{{ formatDateTime(entry.created_at) }}</time>
          <code>{{ entry.action }}</code>
        </h2>
        <p>
          Actor: <strong>{{ actorText(entry) }}</strong> · Target:
          <strong>{{ targetText(entry) }}</strong> · IP: {{ entry.ip ?? '-' }}
        </p>
        <dl v-if="entry.details.length > 0" class="details">
          <template v-for="detail in entry.details" :key="detail.key">
            <dt>{{ detail.key }}</dt>
            <dd>{{ detail.value }}</dd>
          </template>
        </dl>
      </li>
    </ol>
    <button
      v-if="nextBefore !== null"
      type="button"
      class="btn btn--quiet"
      :disabled="loadingMore"
      @click="loadMore"
    >
      Load more
    </button>
  </section>
</template>

<style scoped>
.entries {
  display: grid;
  gap: 0.75rem;
  padding: 0;
  list-style: none;
}

.entry__title {
  display: flex;
  flex-wrap: wrap;
  gap: 0.75rem;
  align-items: baseline;
  font-size: 1rem;
}

.details {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 0.125rem 1rem;
  margin: 0;
}

.details dt {
  color: var(--color-text-muted);
}

.details dd {
  margin: 0;
  overflow-wrap: anywhere;
}
</style>
