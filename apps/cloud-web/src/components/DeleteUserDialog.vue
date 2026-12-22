<script setup lang="ts">
// An admin deletes a user (ADR 0056, ADR 0078). The modal says what happens and asks for the username; the button
// stays disabled until the text matches exactly. The field gets the focus when the modal opens, and Escape or
// Cancel closes it.
import { ModalDialog } from '@gtt/ui/components'
import TrashIcon from '@gtt/ui/icons/trash.svg?component'
import { computed, ref, useId } from 'vue'
import TextField from './TextField.vue'

const props = defineProps<{ username: string; busy: boolean; error: string | null }>()
const emit = defineEmits<{ confirm: []; cancel: [] }>()

const typed = ref('')
const matches = computed(() => typed.value === props.username)
const formId = useId()

function onSubmit(): void {
  if (matches.value && !props.busy) emit('confirm')
}
</script>

<template>
  <ModalDialog :title="`Delete ${username}`" :icon="TrashIcon" :busy="busy" @close="emit('cancel')">
    <p>
      The account is disabled at once, and the user is signed out everywhere. Other people no longer
      see the user. After 30 days the server removes the data of the user for good. Until then you
      can stop it with Cancel deletion.
    </p>
    <p>To confirm, type <code class="confirm-text">{{ username }}</code></p>
    <form :id="formId" class="form" novalidate @submit.prevent="onSubmit">
      <TextField
        v-model="typed"
        label="Type the username to confirm"
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        data-autofocus
      />
    </form>
    <p v-if="error" class="alert" role="alert">{{ error }}</p>
    <template #actions>
      <button type="button" class="btn btn--quiet" :disabled="busy" @click="emit('cancel')">
        Cancel
      </button>
      <button type="submit" :form="formId" class="btn btn--negative" :disabled="!matches || busy">
        Delete user
      </button>
    </template>
  </ModalDialog>
</template>
