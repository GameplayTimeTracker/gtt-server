<script setup lang="ts">
// An admin sets a temporary password for a user. The user must change it at the next sign-in. The field gets the
// focus when the modal opens, and Escape or Cancel closes it.
import { ModalDialog } from '@gtt/ui/components'
import KeyIcon from '@gtt/ui/icons/key.svg?component'
import { ref, useId } from 'vue'
import { fieldMessage } from '../messages'
import { passwordProblem } from '../validation'
import FormField from './FormField.vue'

defineProps<{ username: string; busy: boolean; error: string | null }>()
const emit = defineEmits<{ submit: [password: string]; cancel: [] }>()

const password = ref('')
const formId = useId()
/** What is wrong with the typed password. `error` is what the server said. */
const problem = ref<string | null>(null)
const input = ref<HTMLInputElement | null>(null)

function onSubmit(): void {
  const found = passwordProblem(password.value)
  problem.value = found ? fieldMessage('temporary_password', found) : null
  if (found === null) emit('submit', password.value)
  else input.value?.focus()
}
</script>

<template>
  <ModalDialog
    :title="`Reset the password of ${username}`"
    :icon="KeyIcon"
    :busy="busy"
    @close="emit('cancel')"
  >
    <form :id="formId" class="form" novalidate @submit.prevent="onSubmit">
      <FormField
        v-slot="{ id, describedby, invalid }"
        :label="`Temporary password for ${username}`"
        hint="At least 12 characters. The user must change it at the next sign-in, and every session of the user ends."
        :error="problem"
      >
        <input
          :id="id"
          ref="input"
          v-model="password"
          class="input"
          type="password"
          autocomplete="new-password"
          data-autofocus
          :aria-invalid="invalid ? 'true' : undefined"
          :aria-describedby="describedby"
        />
      </FormField>
    </form>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <template #actions>
      <button type="button" class="btn btn--quiet" :disabled="busy" @click="emit('cancel')">
        Cancel
      </button>
      <button type="submit" :form="formId" class="btn" :disabled="busy">
        Set temporary password
      </button>
    </template>
  </ModalDialog>
</template>
