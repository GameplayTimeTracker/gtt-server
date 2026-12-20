<script setup lang="ts">
// Rankings (ADR 0076, ADR 0078): the overall ranking of the server.
import PageHeading from '../components/PageHeading.vue'
import RankingPanel from '../components/RankingPanel.vue'
</script>

<template>
  <section class="page">
    <PageHeading>Rankings</PageHeading>
    <RankingPanel title="Overall" />
  </section>
</template>
