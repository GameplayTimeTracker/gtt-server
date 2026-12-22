<script setup lang="ts">
// The user's own account: who they are, the display name, the password and the active web sessions.
import GlobeIcon from '@gtt/ui/icons/globe.svg?component'
import { ref } from 'vue'
import ChangePasswordForm from '../components/ChangePasswordForm.vue'
import DeleteAccountForm from '../components/DeleteAccountForm.vue'
import DisplayNameForm from '../components/DisplayNameForm.vue'
import PageHeading from '../components/PageHeading.vue'
import PictureSection from '../components/PictureSection.vue'
import SessionList from '../components/SessionList.vue'
import { sessionState } from '../stores/session'

const sessions = ref<InstanceType<typeof SessionList> | null>(null)
</script>

<template>
  <section class="page">
    <div class="page-head">
      <PageHeading>Profile</PageHeading>
      <div
        v-if="sessionState.user?.permissions.includes('stats.view_public')"
        class="page-head__actions"
      >
        <RouterLink class="btn btn--quiet" to="user" :params="{ id: sessionState.user.id }">
          <GlobeIcon class="icon" aria-hidden="true" />
          View your public profile
        </RouterLink>
      </div>
    </div>

    <section v-if="sessionState.user" class="panel" aria-labelledby="account-title">
      <h2 id="account-title">Account</h2>
      <dl class="facts">
        <dt>Email</dt>
        <dd>{{ sessionState.user.email }}</dd>
        <dt>Username</dt>
        <dd>{{ sessionState.user.username }}</dd>
        <dt>Roles</dt>
        <dd>{{ sessionState.user.roles.join(', ') || 'none' }}</dd>
      </dl>
      <DisplayNameForm />
    </section>

    <PictureSection />

    <section class="panel" aria-labelledby="password-title">
      <h2 id="password-title">Password</h2>
      <ChangePasswordForm :forced="false" @changed="sessions?.reload()" />
    </section>

    <SessionList ref="sessions" />

    <section class="panel" aria-labelledby="delete-title">
      <h2 id="delete-title">Delete account</h2>
      <DeleteAccountForm />
    </section>
  </section>
</template>
