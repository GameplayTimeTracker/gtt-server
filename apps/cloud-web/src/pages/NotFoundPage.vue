<script setup lang="ts">
import { EmptyState } from '@gtt/ui/components'
import FileQuestionIcon from '@gtt/ui/icons/file-question.svg?component'
import PageHeading from '../components/PageHeading.vue'
</script>

<template>
  <section class="page">
    <PageHeading>Page not found</PageHeading>
    <section class="panel">
      <EmptyState :icon="FileQuestionIcon" title="This page does not exist.">
        <template #action>
          <RouterLink class="btn" to="home">Go to the start page</RouterLink>
        </template>
      </EmptyState>
    </section>
  </section>
</template>
