<script setup lang="ts">
// Privacy (ADR 0073, ADR 0078): the default visibility, and the private session. A change is saved at once with
// `PATCH /api/v1/me/privacy`, and the answer replaces what the page shows. The server's clock decides when a timed
// private session ends, so the page asks for hours, not for a time.
import GlobeIcon from '@gtt/ui/icons/globe.svg?component'
import LockIcon from '@gtt/ui/icons/lock.svg?component'
import { computed, onMounted, ref, type Component } from 'vue'
import type { PrivacySettings, PrivacyUpdate, Visibility } from '../api/bindings'
import { isApiError } from '../api/client'
import { getPrivacy, updatePrivacy } from '../api/endpoints'
import PageHeading from '../components/PageHeading.vue'
import StatusMessage from '../components/StatusMessage.vue'
import { formatUntil } from '../format'
import { describeError } from '../messages'

const settings = ref<PrivacySettings | null>(null)
const loadError = ref<string | null>(null)
const error = ref<string | null>(null)
const status = ref<string | null>(null)
const busy = ref(false)

const VISIBILITIES: { value: Visibility; label: string; meaning: string; icon: Component }[] = [
  {
    value: 'public',
    label: 'Public',
    icon: GlobeIcon,
    meaning:
      'Other people on this server can see what you play now, your profile, your time and your place in the rankings.',
  },
  {
    value: 'private',
    label: 'Private',
    icon: LockIcon,
    meaning:
      'Other people see nothing of you: no live game, no profile and no place in the rankings. You still see all of your own data.',
  },
]

const privateSession = computed(() => {
  const session = settings.value?.private_session
  if (!session || session.mode === 'off') return 'Off'
  if (session.mode === 'on') return 'On until you turn it off'
  return `On until ${formatUntil(session.until)}`
})
const isOn = computed(
  () => settings.value !== null && settings.value.private_session.mode !== 'off',
)

async function load(): Promise<void> {
  try {
    settings.value = await getPrivacy()
    loadError.value = null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    loadError.value = describeError(thrown)
  }
}

async function change(update: PrivacyUpdate, message: string): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = null
  status.value = null
  try {
    settings.value = await updatePrivacy(update)
    status.value = message
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
  } finally {
    busy.value = false
  }
}

const setVisibility = (value: Visibility) =>
  change({ default_visibility: value }, `Your default visibility is now ${value}.`)

onMounted(load)
</script>

<template>
  <section class="page">
    <PageHeading>Privacy</PageHeading>
    <p v-if="loadError" class="alert" role="alert">
      {{ loadError }} <button type="button" class="btn btn--quiet" @click="load">Try again</button>
    </p>
    <p v-else-if="settings === null" class="muted">Loading…</p>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <StatusMessage :message="status" />

    <template v-if="settings">
      <section class="panel" aria-labelledby="visibility-title">
        <h2 id="visibility-title">Default visibility</h2>
        <fieldset class="choices" :disabled="busy">
          <legend class="visually-hidden">Default visibility</legend>
          <label v-for="item in VISIBILITIES" :key="item.value" class="choice">
            <input
              type="radio"
              name="default-visibility"
              :value="item.value"
              :checked="settings.default_visibility === item.value"
              @change="setVisibility(item.value)"
            />
            <component :is="item.icon" class="icon" aria-hidden="true" />
            <span>
              <span class="choice__label">{{ item.label }}</span>
              <span class="choice__text">{{ item.meaning }}</span>
            </span>
          </label>
        </fieldset>
      </section>

      <section class="panel" aria-labelledby="session-title">
        <h2 id="session-title">Private session</h2>
        <p class="muted">
          A private session hides what you play for a while, without a change of the default. A game
          that you play in it stays hidden, also after the session ends.
        </p>
        <p>State: <strong>{{ privateSession }}</strong></p>
        <p v-if="settings.default_visibility === 'private'" class="muted">
          Your default visibility is private, so you are hidden whatever this says.
        </p>
        <div class="form-actions">
          <button
            type="button"
            class="btn btn--quiet"
            :disabled="busy"
            @click="change({ private_session: { mode: 'for', hours: 1 } }, 'Private for 1 hour.')"
          >
            For 1 hour
          </button>
          <button
            type="button"
            class="btn btn--quiet"
            :disabled="busy"
            @click="change({ private_session: { mode: 'for', hours: 4 } }, 'Private for 4 hours.')"
          >
            For 4 hours
          </button>
          <button
            type="button"
            class="btn btn--quiet"
            :disabled="busy"
            @click="change({ private_session: { mode: 'on' } }, 'Private until you turn it off.')"
          >
            Until I turn it off
          </button>
          <button
            type="button"
            class="btn btn--quiet"
            :disabled="busy || !isOn"
            @click="change({ private_session: { mode: 'off' } }, 'The private session is off.')"
          >
            Turn off
          </button>
        </div>
      </section>
    </template>
  </section>
</template>
