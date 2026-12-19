<script setup lang="ts">
// The retention policies of a game (ADR 0062, ADR 0065): the desktop's sentence "Keep the newest [N] snapshots
// [and | or] snapshots newer than [X] days", once for auto and once for manual snapshots. An empty box is no limit.
// Save first asks the server with `dry_run`; when snapshots would move to the trash, a confirmation names the number.
import { onMounted, reactive, ref } from 'vue'
import { isApiError } from '../api/client'
import { getRetention, putRetention } from '../api/endpoints'
import type { GameRetention, RetentionPolicy, RetentionRule } from '../api/bindings'
import { describeError, fieldMessage } from '../messages'
import StatusMessage from './StatusMessage.vue'

const props = defineProps<{ userGameId: string }>()
const emit = defineEmits<{
  /** A saved policy moved this many snapshots to the trash. */
  trashed: [count: number]
}>()

const KEEP_LAST = { min: 1, max: 1000 }
const KEEP_DAYS = { min: 1, max: 3650 }

type Kind = 'auto' | 'manual'
interface Draft {
  keepLast: string
  keepDays: string
  rule: RetentionRule
}

const KINDS: { kind: Kind; title: string }[] = [
  { kind: 'auto', title: 'Automatic snapshots' },
  { kind: 'manual', title: 'Manual snapshots' },
]

const loaded = ref(false)
const drafts = reactive<Record<Kind, Draft>>({
  auto: { keepLast: '', keepDays: '', rule: 'or' },
  manual: { keepLast: '', keepDays: '', rule: 'or' },
})
const errors = reactive<Record<string, string>>({})
const error = ref<string | null>(null)
const status = ref<string | null>(null)
const busy = ref(false)
const pending = ref<{ body: GameRetention; trashed: number } | null>(null)

function fill(retention: GameRetention): void {
  for (const { kind } of KINDS) {
    const policy = retention[kind]
    drafts[kind] = {
      keepLast: policy.keep_last === null ? '' : String(policy.keep_last),
      keepDays: policy.keep_days === null ? '' : String(policy.keep_days),
      rule: policy.rule,
    }
  }
}

function clearErrors(): void {
  for (const key of Object.keys(errors)) delete errors[key]
}

/** A box as a number, `null` when empty. `undefined` when it holds something else than a whole number in range. */
function parseLimit(text: string, range: { min: number; max: number }): number | null | undefined {
  const trimmed = text.trim()
  if (trimmed === '') return null
  if (!/^\d+$/.test(trimmed)) return undefined
  const value = Number(trimmed)
  return value >= range.min && value <= range.max ? value : undefined
}

/** The policies of the boxes, or `null` after the messages of the wrong boxes were set. */
function read(): GameRetention | null {
  clearErrors()
  const result = {} as GameRetention
  for (const { kind } of KINDS) {
    const draft = drafts[kind]
    const keepLast = parseLimit(draft.keepLast, KEEP_LAST)
    const keepDays = parseLimit(draft.keepDays, KEEP_DAYS)
    if (keepLast === undefined) {
      errors[`${kind}.keep_last`] = fieldMessage(`${kind}.keep_last`, 'validation.out_of_range')
    }
    if (keepDays === undefined) {
      errors[`${kind}.keep_days`] = fieldMessage(`${kind}.keep_days`, 'validation.out_of_range')
    }
    if (keepLast === undefined || keepDays === undefined) continue
    result[kind] = { keep_last: keepLast, keep_days: keepDays, rule: draft.rule } as RetentionPolicy
  }
  return Object.keys(errors).length > 0 ? null : result
}

function fail(thrown: unknown): void {
  if (!isApiError(thrown)) throw thrown
  if (thrown.code === 'validation.failed' && thrown.details) {
    for (const [field, code] of Object.entries(thrown.details)) {
      errors[field] = fieldMessage(field, code)
    }
  } else {
    error.value = describeError(thrown)
  }
}

async function save(): Promise<void> {
  if (busy.value) return
  status.value = error.value = null
  pending.value = null
  const body = read()
  if (!body) return
  busy.value = true
  try {
    const check = await putRetention(props.userGameId, { ...body, dry_run: true })
    if (check.trashed > 0) pending.value = { body, trashed: check.trashed }
    else await commit(body)
  } catch (thrown) {
    fail(thrown)
  } finally {
    busy.value = false
  }
}

async function commit(body: GameRetention): Promise<void> {
  const answer = await putRetention(props.userGameId, { ...body, dry_run: false })
  fill(answer.retention)
  pending.value = null
  status.value =
    answer.trashed > 0
      ? `Retention saved. ${answer.trashed} ${answer.trashed === 1 ? 'snapshot' : 'snapshots'} moved to the trash.`
      : 'Retention saved.'
  if (answer.trashed > 0) emit('trashed', answer.trashed)
}

async function confirm(): Promise<void> {
  if (busy.value || !pending.value) return
  busy.value = true
  error.value = null
  try {
    await commit(pending.value.body)
  } catch (thrown) {
    pending.value = null
    fail(thrown)
  } finally {
    busy.value = false
  }
}

onMounted(async () => {
  try {
    fill(await getRetention(props.userGameId))
    loaded.value = true
  } catch (thrown) {
    fail(thrown)
  }
})
</script>

<template>
  <section class="panel" aria-labelledby="retention-title">
    <h2 id="retention-title">Retention</h2>
    <p class="muted">
      Snapshots that fall outside a policy move to the trash. Leave a box empty for no limit. The
      newest snapshot of a game is always kept.
    </p>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <p v-if="!loaded && !error" class="muted">Loading…</p>
    <form v-if="loaded" class="form" novalidate @submit.prevent="save">
      <fieldset v-for="{ kind, title } in KINDS" :key="kind" class="retention__policy">
        <legend>{{ title }}</legend>
        <p class="retention__sentence">
          Keep the newest
          <label class="visually-hidden" :for="`ret-${kind}-last`">
            {{ title }}: number of newest snapshots to keep
          </label>
          <input
            :id="`ret-${kind}-last`"
            v-model="drafts[kind].keepLast"
            class="input retention__number"
            type="text"
            inputmode="numeric"
            placeholder="all"
            :aria-invalid="errors[`${kind}.keep_last`] ? 'true' : undefined"
          />
          snapshots
          <label class="visually-hidden" :for="`ret-${kind}-rule`">
            {{ title }}: how the two limits combine
          </label>
          <select :id="`ret-${kind}-rule`" v-model="drafts[kind].rule" class="select">
            <option value="and">and</option>
            <option value="or">or</option>
          </select>
          snapshots newer than
          <label class="visually-hidden" :for="`ret-${kind}-days`">
            {{ title }}: age in days of the snapshots to keep
          </label>
          <input
            :id="`ret-${kind}-days`"
            v-model="drafts[kind].keepDays"
            class="input retention__number"
            type="text"
            inputmode="numeric"
            placeholder="any"
            :aria-invalid="errors[`${kind}.keep_days`] ? 'true' : undefined"
          />
          days.
        </p>
        <p v-if="errors[`${kind}.keep_last`]" class="field__error" role="alert">
          {{ title }}, newest snapshots: {{ errors[`${kind}.keep_last`] }}
        </p>
        <p v-if="errors[`${kind}.keep_days`]" class="field__error" role="alert">
          {{ title }}, days: {{ errors[`${kind}.keep_days`] }}
        </p>
      </fieldset>

      <div v-if="pending" class="retention__confirm" role="group" aria-label="Confirm retention">
        <p>
          This moves {{ pending.trashed }} {{ pending.trashed === 1 ? 'snapshot' : 'snapshots' }} to
          the trash. Continue?
        </p>
        <button type="button" class="btn btn--negative" :disabled="busy" @click="confirm">
          Yes, save and move to the trash
        </button>
        <button type="button" class="btn btn--quiet" :disabled="busy" @click="pending = null">
          Cancel
        </button>
      </div>
      <div v-else class="form-actions">
        <button type="submit" class="btn" :disabled="busy">Save retention</button>
      </div>
    </form>
    <StatusMessage :message="status" />
  </section>
</template>

<style scoped>
.retention__policy {
  margin: 0;
  padding: 0.5rem 0 0;
  border: 0;
}

.retention__policy legend {
  padding: 0;
  font-weight: 600;
}

.retention__sentence {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
  margin: 0.5rem 0;
}

.retention__number {
  width: 6rem;
}

.retention__confirm {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.retention__confirm p {
  flex-basis: 100%;
  margin: 0;
}
</style>
