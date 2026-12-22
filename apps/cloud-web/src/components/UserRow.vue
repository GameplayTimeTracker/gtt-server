<script setup lang="ts">
// One user in the admin list, laid out as one form (ADR 0093 § 4): who they are with the actions on the account at the
// right, then the role and the quota as two fields side by side. The actions: the user's saves (for admins with
// `files.read_any`), reset the password and delete, which both ask in a modal, disable or enable, and cancel a pending
// deletion. The server decides each one; its error shows in the row, in plain words, or in the open modal.
import KeyIcon from '@gtt/ui/icons/key.svg?component'
import HardDriveIcon from '@gtt/ui/icons/hard-drive.svg?component'
import TrashIcon from '@gtt/ui/icons/trash.svg?component'
import { IconButton } from '@gtt/ui/components'
import { computed, nextTick, ref, watch } from 'vue'
import type { AdminUser, UserStorage } from '../api/bindings'
import { isApiError } from '../api/client'
import {
  cancelUserDeletion,
  deleteUser,
  resetPassword,
  setRoles,
  updateUser,
} from '../api/endpoints'
import { formatDateTime, formatDay, localDay } from '../format'
import { describeError } from '../messages'
import { hasPermission, sessionState } from '../stores/session'
import DeleteUserDialog from './DeleteUserDialog.vue'
import UserAvatar from './UserAvatar.vue'
import QuotaEditor from './QuotaEditor.vue'
import ResetPasswordForm from './ResetPasswordForm.vue'

const props = defineProps<{
  user: AdminUser
  /** The roles that a user can get. */
  roleNames: readonly string[]
  /** The row of the logged-in admin, who cannot disable their own account. */
  self: boolean
  /** The user's storage row, for admins with `storage.view`; without it there is no quota editor. */
  storage?: UserStorage | null
}>()
const emit = defineEmits<{
  updated: [user: AdminUser, message: string]
  quotaSaved: [storage: UserStorage]
}>()

const canReadSaves = computed(() => hasPermission(sessionState.user, 'files.read_any'))

const NO_ROLE = ''
const currentRole = (): string => (props.user.roles.length === 1 ? props.user.roles[0]! : NO_ROLE)

const busy = ref(false)
const error = ref<string | null>(null)
const draftRole = ref(currentRole())
const resetting = ref(false)
const deleting = ref(false)
const pending = computed(() => props.user.deletion_requested_at !== null)
const purgeDate = computed(() =>
  props.user.purge_after ? formatDay(localDay(new Date(props.user.purge_after))) : null,
)

// A new answer from the server (a saved role) replaces the draft.
watch(
  () => props.user.roles,
  () => (draftRole.value = currentRole()),
)

async function act(task: () => Promise<[AdminUser, string]>): Promise<boolean> {
  if (busy.value) return false
  busy.value = true
  error.value = null
  try {
    emit('updated', ...(await task()))
    return true
  } catch (thrown) {
    if (!isApiError(thrown)) throw thrown
    error.value = describeError(thrown)
    return false
  } finally {
    busy.value = false
  }
}

const toggleActive = () =>
  act(async () => {
    const updated = await updateUser(props.user.id, { is_active: !props.user.is_active })
    return [
      updated,
      updated.is_active
        ? `${updated.username} was enabled.`
        : `${updated.username} was disabled and signed out.`,
    ]
  })

const saveRole = () =>
  act(async () => {
    const updated = await setRoles(props.user.id, { roles: [draftRole.value] })
    return [updated, `${updated.username} now has the role ${draftRole.value}.`]
  })

const cancelDeletion = () =>
  act(async () => {
    const updated = await cancelUserDeletion(props.user.id)
    return [updated, `The deletion of ${updated.username} was cancelled, and the user is enabled.`]
  })

/** Opens a modal. An error of an earlier action is not the modal's. */
function open(dialog: 'reset' | 'delete'): void {
  error.value = null
  if (dialog === 'reset') resetting.value = true
  else deleting.value = true
}

async function confirmDelete(): Promise<void> {
  const done = await act(async () => {
    const updated = await deleteUser(props.user.id)
    return [
      updated,
      `${updated.username} was disabled and will be deleted${
        updated.purge_after ? ` on ${formatDay(localDay(new Date(updated.purge_after)))}` : ''
      }.`,
    ]
  })
  if (!done) return
  deleting.value = false
  // The Delete button is gone; the focus goes to the action that undoes it.
  await nextTick()
  document.getElementById(`cancel-deletion-${props.user.id}`)?.focus()
}

async function submitReset(password: string): Promise<void> {
  const done = await act(async () => {
    await resetPassword(props.user.id, { temporary_password: password })
    return [
      { ...props.user, must_change_password: true },
      `${props.user.username} has a temporary password. They must choose a new one at the next sign-in, and their sessions were signed out.`,
    ]
  })
  if (done) resetting.value = false
}
</script>

<template>
  <li class="row user">
    <div class="user__head">
      <UserAvatar :name="user.display_name || user.username" :avatar="user.avatar" :size="40" />
      <div class="user__who">
        <div class="user__name">
          <strong>{{ user.username }}</strong>
          <span v-if="self" class="tag">You</span>
          <span v-if="!user.is_active" class="tag">Disabled</span>
          <span v-if="user.must_change_password" class="tag">Must change password</span>
          <span v-if="pending" class="tag">
            Deletion pending<template v-if="purgeDate">, purged on {{ purgeDate }}</template>
          </span>
        </div>
        <div class="muted user__meta">
          {{ user.email }}
          <template v-if="user.display_name"> · {{ user.display_name }}</template>
          · Created {{ formatDateTime(user.created_at) }}
        </div>
      </div>
      <div class="user__actions tooltip-end">
        <button
          v-if="pending"
          :id="`cancel-deletion-${user.id}`"
          type="button"
          class="btn btn--quiet"
          :disabled="busy"
          :aria-label="`Cancel the deletion of ${user.username}`"
          @click="cancelDeletion"
        >
          Cancel deletion
        </button>
        <button
          v-if="!self && !pending"
          type="button"
          class="btn btn--quiet"
          :disabled="busy"
          :aria-label="`${user.is_active ? 'Disable' : 'Enable'} ${user.username}`"
          @click="toggleActive"
        >
          {{ user.is_active ? 'Disable' : 'Enable' }}
        </button>
        <span v-if="canReadSaves" class="has-tooltip">
          <RouterLink
            to="adminUserSaves"
            :params="{ id: user.id }"
            class="icon-btn icon-btn--quiet"
            :aria-label="`Saves of ${user.username}`"
          >
            <HardDriveIcon class="icon" aria-hidden="true" />
          </RouterLink>
          <span class="tooltip" aria-hidden="true">Saves of {{ user.username }}</span>
        </span>
        <IconButton
          :label="`Reset the password of ${user.username}`"
          :icon="KeyIcon"
          variant="quiet"
          :disabled="busy"
          @click="open('reset')"
        />
        <IconButton
          v-if="!self && !pending"
          :label="`Delete ${user.username}`"
          :icon="TrashIcon"
          variant="quiet"
          :disabled="busy"
          @click="open('delete')"
        />
      </div>
    </div>
    <p v-if="error && !deleting && !resetting" class="alert" role="alert">{{ error }}</p>
    <div class="user__fields">
      <form class="field" novalidate @submit.prevent="saveRole">
        <label class="field__label" :for="`role-${user.id}`"
          >Role<span class="visually-hidden"> of {{ user.username }}</span></label
        >
        <div class="user__field-row">
          <select
            :id="`role-${user.id}`"
            v-model="draftRole"
            class="select user__role"
            :disabled="busy"
          >
            <option v-if="currentRole() === NO_ROLE" :value="NO_ROLE" disabled>
              {{ user.roles.length === 0 ? 'No role' : 'Several roles' }}
            </option>
            <option v-for="name in roleNames" :key="name" :value="name">{{ name }}</option>
          </select>
          <button
            type="submit"
            class="btn btn--quiet"
            :disabled="busy || draftRole === currentRole()"
            :aria-label="`Set the role of ${user.username}`"
          >
            Set role
          </button>
        </div>
      </form>
      <QuotaEditor v-if="storage" :storage="storage" @saved="emit('quotaSaved', $event)" />
    </div>
    <DeleteUserDialog
      v-if="deleting"
      :username="user.username"
      :busy="busy"
      :error="error"
      @confirm="confirmDelete"
      @cancel="deleting = false"
    />
    <ResetPasswordForm
      v-if="resetting"
      :username="user.username"
      :busy="busy"
      :error="error"
      @submit="submitReset"
      @cancel="resetting = false"
    />
  </li>
</template>

<style scoped>
.user {
  flex-direction: column;
  align-items: stretch;
  gap: 1rem;
  padding: 1rem;
}

.user__head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.75rem;
}

.user__who {
  flex: 1 1 18rem;
  min-width: 0;
}

.user__name {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.25rem 0.5rem;
}

.user__meta {
  overflow-wrap: anywhere;
}

.user__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

/* The role and the quota: the same two columns for every user, so the fields line up down the page. */
.user__fields {
  display: grid;
  grid-template-columns: minmax(0, 2fr) minmax(0, 3fr);
  gap: 1rem 1.5rem;
}

.user__field-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

.user__role {
  flex: 1;
  min-width: 8rem;
}

@media (max-width: 47.99rem) {
  .user__fields {
    grid-template-columns: minmax(0, 1fr);
  }

  /* The name stays beside the picture, and the actions go under them. */
  .user__who {
    flex-basis: calc(100% - 3.25rem);
  }
}
</style>
