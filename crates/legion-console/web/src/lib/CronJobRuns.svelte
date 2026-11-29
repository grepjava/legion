<script lang="ts">
  // A CronJob's runs: the Jobs it made (labelled legion.cronjob=NAME),
  // newest first, followed as they start and end. They were found only by
  // filtering the Jobs list on the label.
  import { follow, type LObject } from './api.ts';
  import { tone } from './columns.ts';
  import { t } from './i18n.svelte.ts';

  let { cronJob }: { cronJob: LObject } = $props();
  const ns = $derived(cronJob.metadata.namespace ?? '');
  const name = $derived(cronJob.metadata.name);

  let jobs: LObject[] = $state([]);
  let error = $state('');
  $effect(() =>
    follow(
      'Job',
      ns,
      (all) => {
        jobs = all.filter((j) => j.metadata.labels?.['legion.cronjob'] === name);
        error = '';
      },
      (e) => (error = e.message)
    )
  );
  // Newest first: by when it started, else by its name (a run's name
  // carries its scheduled time).
  const runs = $derived(
    [...jobs].sort(
      (a, b) =>
        String(b.status?.started ?? '').localeCompare(String(a.status?.started ?? '')) ||
        b.metadata.name.localeCompare(a.metadata.name)
    )
  );
  const when = (s?: string) => (s ? new Date(s).toLocaleString() : '');
</script>

<section class="runs">
  <h3>{t('Runs')}</h3>
  {#if error}
    <p class="error">{error}</p>
  {:else if !runs.length}
    <p class="muted">{t('No runs yet. A run is a Job, made at each time the schedule gives, or by Run now.')}</p>
  {:else}
    <table>
      <thead>
        <tr>
          <th scope="col">{t('Job')}</th>
          <th scope="col">{t('State')}</th>
          <th scope="col">{t('Started')}</th>
          <th scope="col">{t('Finished')}</th>
          <th scope="col">{t('Tasks')}</th>
        </tr>
      </thead>
      <tbody>
        {#each runs as j (j.metadata.uid)}
          {@const state = String(j.status?.state ?? '')}
          <tr>
            <td><a href="/k/Job/{encodeURIComponent(ns)}/{encodeURIComponent(j.metadata.name)}">{j.metadata.name}</a></td>
            <td>{#if state}<span class="state {tone(state)}">{state}</span>{:else}<span class="muted">—</span>{/if}</td>
            <td>{when(j.status?.started) || '—'}</td>
            <td>{when(j.status?.finished) || '—'}</td>
            <td
              >{t('{ok} succeeded, {bad} failed, {active} running', {
                ok: j.status?.succeeded ?? 0,
                bad: j.status?.failed ?? 0,
                active: j.status?.active ?? 0
              })}</td
            >
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</section>

<style>
  .runs {
    margin-top: 1rem;
  }
</style>
