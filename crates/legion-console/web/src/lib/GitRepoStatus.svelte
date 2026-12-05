<script lang="ts">
  // Managed objects, last unified diff, and sync history for a GitRepo's
  // Details tab.
  import type { LObject } from './api.ts';
  import Diff from './Diff.svelte';
  import { tone } from './columns.ts';
  import { t } from './i18n.svelte.ts';

  interface Managed {
    kind: string;
    name: string;
    state: string;
    message?: string;
  }

  interface HistoryEntry {
    atMs: number;
    commit?: string;
    outcome: string;
    created: number;
    updated: number;
    pruned: number;
    message?: string;
  }

  let { repo }: { repo: LObject } = $props();
  const ns = $derived(repo.metadata.namespace ?? '');
  const managed = $derived((repo.status?.managed ?? []) as Managed[]);
  const history = $derived((repo.status?.history ?? []) as HistoryEntry[]);
  const diff = $derived(String(repo.status?.diff ?? ''));

  const shortCommit = (c?: string) => (c && c.length > 10 ? c.slice(0, 10) : (c ?? ''));
  const objTone = (s: string) =>
    s === 'failed' || s === 'conflict'
      ? 'bad'
      : s === 'created' || s === 'updated'
        ? 'good'
        : tone(s);
</script>

<section class="card gitops-section">
  <h2>{t('Managed objects')} <span class="muted">({managed.length})</span></h2>
  {#if managed.length}
    <table>
      <thead>
        <tr>
          <th>{t('Kind')}</th>
          <th>{t('Name')}</th>
          <th>{t('State')}</th>
          <th>{t('Message')}</th>
        </tr>
      </thead>
      <tbody>
        {#each managed as m (`${m.kind}/${m.name}`)}
          <tr>
            <td>{m.kind}</td>
            <td>
              <a href="/k/{encodeURIComponent(m.kind)}/{encodeURIComponent(ns)}/{encodeURIComponent(m.name)}"
                >{m.name}</a
              >
            </td>
            <td><span class="state {objTone(m.state)}">{m.state}</span></td>
            <td class="muted">{m.message ?? ''}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {:else}
    <p class="muted">{t('No managed objects recorded yet.')}</p>
  {/if}
</section>

{#if diff}
  <section class="card gitops-section">
    <h2>{t('Last diff')}</h2>
    <Diff text={diff} />
  </section>
{/if}

<section class="card gitops-section">
  <h2>{t('Sync history')}</h2>
  {#if history.length}
    <table>
      <thead>
        <tr>
          <th>{t('Time')}</th>
          <th>{t('Commit')}</th>
          <th>{t('Outcome')}</th>
          <th>{t('Changes')}</th>
          <th>{t('Message')}</th>
        </tr>
      </thead>
      <tbody>
        {#each history as h, i (`${h.atMs}-${i}`)}
          <tr>
            <td>{h.atMs ? new Date(h.atMs).toLocaleString() : ''}</td>
            <td><code>{shortCommit(h.commit) || '-'}</code></td>
            <td><span class="state {tone(h.outcome)}">{h.outcome}</span></td>
            <td><code>+{h.created} ~{h.updated} -{h.pruned}</code></td>
            <td class="muted">{h.message ?? ''}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {:else}
    <p class="muted">{t('No sync runs recorded yet.')}</p>
  {/if}
</section>

<style>
  .gitops-section {
    margin-top: 1rem;
  }
  .gitops-section h2 {
    margin: 0 0 0.6rem;
    font-size: 0.95rem;
  }
</style>
