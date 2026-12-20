<script setup lang="ts">
// An admin deletes a user (ADR 0056, ADR 0078). The dialog says what happens and asks for the username; the button
// stays disabled until the text matches exactly. The field gets the focus when the dialog opens, and Escape or
// Cancel closes it.
import { computed, onMounted, ref } from 'vue'
import TextField from './TextField.vue'

const props = defineProps<{ username: string; busy: boolean }>()
const emit = defineEmits<{ confirm: []; cancel: [] }>()

const typed = ref('')
const matches = computed(() => typed.value === props.username)
const root = ref<HTMLElement | null>(null)

function onSubmit(): void {
  if (matches.value && !props.busy) emit('confirm')
}

onMounted(() => root.value?.querySelector('input')?.focus())
</script>

<template>
  <section
    ref="root"
    class="dialog"
    role="dialog"
    :aria-labelledby="`delete-title-${username}`"
    :aria-describedby="`delete-text-${username}`"
    @keydown.esc="emit('cancel')"
  >
    <h3 :id="`delete-title-${username}`">Delete {{ username }}</h3>
    <div :id="`delete-text-${username}`">
      <p>
        The account is disabled at once, and the user is signed out everywhere. Other people no
        longer see the user. After 30 days the server removes the data of the user for good. Until
        then you can stop it with Cancel deletion.
      </p>
      <p>To confirm, type <code class="confirm-text">{{ username }}</code></p>
    </div>
    <form class="form" novalidate @submit.prevent="onSubmit">
      <TextField
        v-model="typed"
        label="Type the username to confirm"
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
      />
      <div class="form-actions">
        <button type="submit" class="btn btn--negative" :disabled="!matches || busy">
          Delete user
        </button>
        <button type="button" class="btn btn--quiet" :disabled="busy" @click="emit('cancel')">
          Cancel
        </button>
      </div>
    </form>
  </section>
</template>

<style scoped>
.dialog {
  padding: 1rem;
  border: 2px solid var(--color-border);
  border-radius: var(--radius-md);
}

.confirm-text {
  font-weight: 600;
  overflow-wrap: anywhere;
  white-space: pre-wrap;
}
</style>
