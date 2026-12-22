<script setup lang="ts">
// Delete the own account (ADR 0056, ADR 0078). The current password is needed, so a stolen session cookie alone
// cannot do it, and a modal asks once more. The account is disabled at once, signed out everywhere and hidden
// from other users; an admin can still cancel it until the purge, 30 days later. After the answer the page goes to
// the login page.
import { ConfirmDialog } from '@gtt/ui/components'
import TrashIcon from '@gtt/ui/icons/trash.svg?component'
import { useRouter } from '@gtt/ui/router'
import { ref } from 'vue'
import { deleteMyAccount } from '../api/endpoints'
import { useForm } from '../composables/useForm'
import { clearPending } from '../oauth'
import type { routes } from '../routes'
import { clearSession } from '../stores/session'
import TextField from './TextField.vue'

const router = useRouter<typeof routes>()
const password = ref('')
const confirming = ref(false)
const { formRef, busy, errors, formError, lastError, invalid, submit } = useForm([
  'current_password',
])

function ask(): void {
  if (password.value === '') {
    invalid({ current_password: 'Enter your current password to delete the account.' })
    return
  }
  confirming.value = true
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
    />
    <p v-if="formError" class="alert" role="alert">{{ formError }}</p>
    <div class="form-actions">
      <button type="submit" class="btn btn--quiet" :disabled="busy">Delete account…</button>
    </div>
  </form>
  <ConfirmDialog
    v-if="confirming"
    title="Delete your account?"
    confirm-label="Delete my account"
    :icon="TrashIcon"
    negative
    :busy="busy"
    @confirm="remove"
    @cancel="confirming = false"
  >
    <p>
      You are signed out everywhere at once. After 30 days the server removes your data for good.
    </p>
  </ConfirmDialog>
</template>
