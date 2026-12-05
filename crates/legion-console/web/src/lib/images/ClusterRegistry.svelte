<script lang="ts">
  // The Images page's Cluster Registry tab: built-in OCI Distribution v2
  // registry served by legion-manager (`local://<ns>/<name>:<tag>`), with
  // status, repositories/tags, one-click Deploy/copy, token minting, and GC.
  import { goto } from '$app/navigation';
  import {
    api,
    bytes,
    type ClusterRegistryRepo,
    type ClusterRegistryStatus,
    type ClusterRegistryToken
  } from '../api.ts';
  import { ask } from '../confirm.svelte.ts';
  import { t } from '../i18n.svelte.ts';
  import Pager from '../Pager.svelte';
  import { session } from '../session.svelte.ts';
  import SortTh from '../SortTh.svelte';
  import { Table } from '../table.svelte.ts';
  import TableBar from '../TableBar.svelte';
  import type { Studio } from './studio.svelte.ts';

  let { studio }: { studio: Studio } = $props();

  type TagRow = {
    repo: string;
    namespace: string;
    tag: string;
    localRef: string;
    digest: string;
    mediaType: string;
    size: number;
    updatedMs: number;
  };

  let status: ClusterRegistryStatus | null = $state(null);
  let repos: ClusterRegistryRepo[] = $state([]);
  let loading = $state(false);
  let allNamespaces = $state(false);
  let minted: ClusterRegistryToken | null = $state(null);
  let tokenPush = $state(true);

  async function refresh() {
    loading = true;
    try {
      const ns = allNamespaces && session.me?.all ? '' : studio.namespace;
      const r = await api.clusterRegistry(ns);
      status = r.status;
      studio.clusterRegistry = r.status;
      repos = r.repos;
    } catch (e) {
      studio.error = (e as Error).message;
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    void studio.namespace;
    void allNamespaces;
    refresh();
  });

  const rows: TagRow[] = $derived(
    repos.flatMap((r) =>
      r.tags.map((tg) => ({
        repo: r.name,
        namespace: r.namespace,
        tag: tg.tag,
        localRef: `local://${r.name}:${tg.tag}`,
        digest: tg.digest,
        mediaType: tg.mediaType,
        size: tg.size,
        updatedMs: tg.updatedMs
      }))
    )
  );

  const untaggedTotal = $derived(repos.reduce((sum, r) => sum + (r.untaggedManifests || 0), 0));

  const table = new Table(() => rows, {
    sorts: {
      repo: (r) => r.repo,
      tag: (r) => r.tag,
      size: (r) => r.size,
      updated: (r) => r.updatedMs,
      digest: (r) => r.digest
    },
    sortBy: 'repo',
    text: (r) => `${r.repo} ${r.tag} ${r.localRef} ${r.digest}`
  });

  function formatTime(ms: number): string {
    if (!ms) return '—';
    return new Date(ms).toLocaleString();
  }

  async function copyText(text: string, label: string) {
    try {
      await navigator.clipboard.writeText(text);
      studio.message = t('Copied {label}', { label });
    } catch {
      studio.error = t('Could not copy to clipboard');
    }
  }

  async function removeTag(row: TagRow) {
    if (!(await ask(t('Delete {ref} from the built-in cluster registry?', { ref: row.localRef })))) {
      return;
    }
    await studio.act(async () => {
      await api.clusterRegistryDelete(row.repo, row.tag);
      await refresh();
      return t('Deleted {ref}', { ref: row.localRef });
    });
  }

  async function runGc(dryRun: boolean) {
    if (
      !dryRun &&
      !(await ask(t('Run garbage collection on the built-in cluster registry now?')))
    ) {
      return;
    }
    await studio.act(async () => {
      const r = await api.clusterRegistryGc({ dry_run: dryRun });
      await refresh();
      return dryRun
        ? t('GC dry-run: {manifests} manifests, {blobs} blobs ({size}) reclaimable', {
            manifests: r.manifestsRemoved,
            blobs: r.blobsRemoved,
            size: bytes(r.bytesReclaimed)
          })
        : t('GC complete: removed {manifests} manifests, {blobs} blobs ({size} reclaimed)', {
            manifests: r.manifestsRemoved,
            blobs: r.blobsRemoved,
            size: bytes(r.bytesReclaimed)
          });
    });
  }

  async function mintToken() {
    await studio.act(async () => {
      const ns = allNamespaces && session.me?.all ? '' : studio.namespace;
      minted = await api.clusterRegistryToken({ namespace: ns, push: tokenPush });
      return t('Minted cluster registry token for {endpoint}', { endpoint: minted.address });
    });
  }
</script>

{#if status && !status.enabled}
  <section class="card">
    <h2>{t('Built-in cluster OCI registry')}</h2>
    <p class="muted">
      {t(
        'The built-in cluster registry is not enabled on this cluster. Start a manager with --registry-listen (for example --registry-listen 0.0.0.0:7490) backed by local/ZFS storage (--registry-dir) or a shared S3 BackupTarget (--registry-s3-target) to push Builds and pull Services via local://<namespace>/<name>:<tag> with zero registry secrets.'
      )}
    </p>
  </section>
{:else}
  <section class="card">
    <div class="bar">
      <h2>{t('Built-in cluster OCI registry')}</h2>
      <div class="controls">
        {#if session.me?.all}
          <label class="choice">
            <input type="checkbox" bind:checked={allNamespaces} />
            {t('All namespaces')}
          </label>
        {/if}
        <button type="button" class="sm" disabled={loading} onclick={refresh}>
          {loading ? t('Refreshing…') : t('Refresh')}
        </button>
        {#if session.me?.all}
          <button type="button" class="sm" disabled={studio.busy} onclick={() => runGc(true)}>
            {t('GC dry-run')}
          </button>
          <button type="button" class="sm" disabled={studio.busy} onclick={() => runGc(false)}>
            {t('Run GC')}
          </button>
        {/if}
      </div>
    </div>

    {#if status}
      <dl class="kv" style="margin-top: 0.75rem">
        <dt>{t('Endpoint')}</dt>
        <dd class="mono">{status.address || '—'}</dd>
        <dt>{t('Backend')}</dt>
        <dd class="mono">{status.backend || '—'}</dd>
        <dt>{t('Repositories')}</dt>
        <dd>{status.repositories}</dd>
        <dt>{t('Blobs')}</dt>
        <dd>{status.blobs}</dd>
        <dt>{t('Storage')}</dt>
        <dd>{bytes(status.bytes)}</dd>
        {#if status.lastGc}
          <dt>{t('Last GC')}</dt>
          <dd>
            {formatTime(status.lastGc.ranAtMs)} · {status.lastGc.manifestsRemoved} {t('manifests')},
            {status.lastGc.blobsRemoved} {t('blobs')} ({bytes(status.lastGc.bytesReclaimed)})
          </dd>
        {/if}
      </dl>
    {/if}

    <div class="controls" style="margin-top: 0.75rem">
      <label class="choice">
        <input type="checkbox" bind:checked={tokenPush} />
        {t('Allow push')}
      </label>
      <button type="button" class="sm" disabled={studio.busy} onclick={mintToken}>
        {t('Mint CLI / Docker token')}
      </button>
    </div>

    {#if minted}
      <div class="card" style="margin-top: 0.75rem">
        <div class="bar">
          <strong>{t('Short-lived registry token')}</strong>
          <div class="controls">
            <button
              type="button"
              class="sm"
              onclick={() =>
                copyText(
                  `docker login ${minted!.address} -u legion -p '${minted!.token}'`,
                  t('docker login command')
                )}
            >
              {t('Copy docker login')}
            </button>
            <button type="button" class="sm" onclick={() => (minted = null)}>
              {t('Dismiss')}
            </button>
          </div>
        </div>
        <p class="muted" style="margin: 0.4rem 0">
          {t('Expires {when}. Scopes: {scopes}', {
            when: formatTime(minted.expiresAtMs),
            scopes: minted.scopes.join(', ')
          })}
        </p>
        <pre class="mono" style="overflow-x: auto; margin: 0">docker login {minted.address} -u legion -p '{minted.token}'</pre>
      </div>
    {/if}
  </section>

  <section class="card" style="margin-top: 1rem">
    <div class="bar">
      <h2>
        {t('Stored images ({n})', { n: rows.length })}
      </h2>
      {#if untaggedTotal > 0}
        <span class="muted">
          {t('{n} untagged manifest(s) eligible after GC grace window', { n: untaggedTotal })}
        </span>
      {/if}
    </div>

    {#if rows.length}
      <TableBar {table} label={t('Search cluster registry images')} />
      <table>
        <caption class="sr-only">{t('Built-in cluster registry images')}</caption>
        <thead>
          <tr>
            <SortTh {table} col="repo">{t('Repository')}</SortTh>
            <SortTh {table} col="tag">{t('Tag')}</SortTh>
            <th scope="col">{t('Reference')}</th>
            <SortTh {table} col="digest">{t('Digest')}</SortTh>
            <SortTh {table} col="size">{t('Size')}</SortTh>
            <SortTh {table} col="updated">{t('Updated')}</SortTh>
            <th scope="col">{t('Actions')}</th>
          </tr>
        </thead>
        <tbody>
          {#each table.rows as row (`${row.repo}:${row.tag}`)}
            <tr>
              <td class="mono">{row.repo}</td>
              <td class="mono">{row.tag}</td>
              <td class="mono">{row.localRef}</td>
              <td class="mono" title={row.digest}>{row.digest.slice(0, 19)}</td>
              <td>{bytes(row.size)}</td>
              <td>{formatTime(row.updatedMs)}</td>
              <td>
                <div class="controls">
                  <button
                    type="button"
                    class="sm"
                    onclick={() => copyText(row.localRef, row.localRef)}
                  >
                    {t('Copy')}
                  </button>
                  <button
                    type="button"
                    class="sm"
                    onclick={() => goto(`/deploy?image=${encodeURIComponent(row.localRef)}`)}
                  >
                    {t('Deploy')}
                  </button>
                  <button
                    type="button"
                    class="sm danger"
                    disabled={!!studio.writeWhy || studio.busy}
                    onclick={() => removeTag(row)}
                  >
                    {t('Delete')}
                  </button>
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      <Pager {table} label={t('Cluster registry images')} />
    {:else if !loading}
      <p class="muted">
        {t(
          'No images stored yet. Push a Build to local://{namespace}/app:v1 or push with `legion registry login`.',
          { namespace: studio.namespace }
        )}
      </p>
    {/if}
  </section>
{/if}
