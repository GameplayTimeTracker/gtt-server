<script setup lang="ts">
// Delete the own account (ADR 0056, ADR 0078). The current password is needed, so a stolen session cookie alone
// cannot do it, and a second step asks once more. The account is disabled at once, signed out everywhere and hidden
// from other users; an admin can still cancel it until the purge, 30 days later. After the answer the page goes to
// the login page.
import { useRouter } from '@gtt/ui/router'
import { nextTick, ref } from 'vue'
import { deleteMyAccount } from '../api/endpoints'
import { useForm } from '../composables/useForm'
import { clearPending } from '../oauth'
import type { routes } from '../routes'
import { clearSession } from '../stores/session'
import TextField from './TextField.vue'

const router = useRouter<typeof routes>()
const password = ref('')
const confirming = ref(false)
const confirmButton = ref<HTMLButtonElement | null>(null)
const { formRef, busy, errors, formError, lastError, invalid, submit } = useForm([
  'current_password',
])

async function ask(): Promise<void> {
  if (password.value === '') {
    invalid({ current_password: 'Enter your current password to delete the account.' })
    return
  }
  confirming.value = true
  await nextTick()
  confirmButton.value?.focus()
}

async function remove(): Promise<void> {
  const done = await submit(async () => {
    await deleteMyAccount(password.value)
  })
  if (done) {
    // The server cleared the cookie; the page forgets the user too.
    clearSession()
    clearPending()
    await router.replace('login')
    return
  }
  // A wrong password (401) goes back to the field, with its own words.
  confirming.value = false
  if (lastError.value?.code === 'auth.invalid_credentials') {
    invalid({ current_password: 'This is not your current password.' })
  }
}
</script>

<template>
  <form ref="formRef" class="form" novalidate @submit.prevent="ask">
    <p>
      Deleting your account disables it at once: you are signed out everywhere, your devices stop
      syncing, and other people no longer see you. After 30 days the server removes your data for
      good. Until then an administrator can stop the deletion.
    </p>
    <TextField
      v-model="password"
      type="password"
      label="Current password, to delete the account"
      autocomplete="current-password"
      :error="errors.current_password"
      :disabled="confirming"
    />
    <p v-if="formError" class="alert" role="alert">{{ formError }}</p>
    <div
      v-if="confirming"
      class="alert confirm"
      role="alertdialog"
      aria-labelledby="confirm-text"
      @keydown.esc="confirming = false"
    >
      <p id="confirm-text"><strong>Delete your account? This starts the 30 days.</strong></p>
      <div class="form-actions">
        <button
          ref="confirmButton"
          type="button"
          class="btn btn--negative"
          :disabled="busy"
          @click="remove"
        >
          Yes, delete my account
        </button>
        <button type="button" class="btn btn--quiet" :disabled="busy" @click="confirming = false">
          Cancel
        </button>
      </div>
    </div>
    <div v-else class="form-actions">
      <button type="submit" class="btn btn--negative" :disabled="busy">Delete account</button>
    </div>
  </form>
</template>

<style scoped>
.confirm {
  display: flex;
  flex-direction: column;
  gap: 0.75rem;
}
</style>
