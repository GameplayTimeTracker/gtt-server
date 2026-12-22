<script setup lang="ts">
// Admin: the registration mode (`closed`, `invite` or `open`). It needs the permission `server.settings`.
import GlobeIcon from '@gtt/ui/icons/globe.svg?component'
import KeyIcon from '@gtt/ui/icons/key.svg?component'
import LockIcon from '@gtt/ui/icons/lock.svg?component'
import { onMounted, ref, type Component } from 'vue'
import type { RegistrationMode } from '../../api/bindings'
import { isApiError } from '../../api/client'
import { getRegistration, setRegistration } from '../../api/endpoints'
import AdminNav from '../../components/AdminNav.vue'
import PageHeading from '../../components/PageHeading.vue'
import StatusMessage from '../../components/StatusMessage.vue'
import { useForm } from '../../composables/useForm'
import { describeError } from '../../messages'
import { patchServerInfo } from '../../stores/serverInfo'

const MODES: readonly { value: RegistrationMode; label: string; help: string; icon: Component }[] =
  [
    { value: 'closed', label: 'Closed', icon: LockIcon, help: 'Only admins create accounts.' },
    {
      value: 'invite',
      label: 'Invite only',
      icon: KeyIcon,
      help: 'Anyone with a single-use invite link can create an account.',
    },
    {
      value: 'open',
      label: 'Open',
      icon: GlobeIcon,
      help: 'Anyone who can reach this server can create an account.',
    },
  ]

const mode = ref<RegistrationMode | null>(null)
const saved = ref<RegistrationMode | null>(null)
const loadError = ref<string | null>(null)
const status = ref<string | null>(null)
const { busy, formError, submit } = useForm([])

async function load(): Promise<void> {
  try {
    saved.value = mode.value = (await getRegistration()).mode
    loadError.value = null
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    loadError.value = describeError(thrown)
  }
}

async function onSave(): Promise<void> {
  if (mode.value === null) return
  status.value = null
  const chosen = mode.value
  const done = await submit(async () => {
    const answer = await setRegistration({ mode: chosen })
    saved.value = mode.value = answer.mode
    // The login page reads the mode from the server info.
    patchServerInfo({ registration_mode: answer.mode })
  })
  if (done) status.value = 'The registration mode was saved.'
}

onMounted(load)
</script>

<template>
  <section class="page">
    <PageHeading>Registration</PageHeading>
    <AdminNav />
    <p v-if="loadError" class="alert" role="alert">
      {{ loadError }} <button type="button" class="btn btn--quiet" @click="load">Try again</button>
    </p>
    <form v-if="mode !== null" class="panel form" @submit.prevent="onSave">
      <h2 id="modes-title">Who can create an account?</h2>
      <fieldset class="choices" aria-labelledby="modes-title">
        <label v-for="option in MODES" :key="option.value" class="choice">
          <input v-model="mode" type="radio" name="registration-mode" :value="option.value" />
          <component :is="option.icon" class="icon" aria-hidden="true" />
          <span>
            <span class="choice__label">{{ option.label }}</span>
            <span class="choice__text">{{ option.help }}</span>
          </span>
        </label>
      </fieldset>
      <p v-if="formError" class="alert" role="alert">{{ formError }}</p>
      <StatusMessage :message="status" />
      <div class="form-actions">
        <button type="submit" class="btn" :disabled="busy || mode === saved">Save</button>
      </div>
    </form>
    <p v-else-if="!loadError" class="muted">Loading…</p>
  </section>
</template>
