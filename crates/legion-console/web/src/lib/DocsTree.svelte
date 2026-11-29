<script lang="ts">
  // The documentation's contents, in the side bar's Docs tab: its
  // sections and their topics, the one open marked, narrowed by the side
  // bar's filter. The topics load when the tab first shows, so the rest of
  // the console does not carry them.
  import { page } from '$app/state';
  import { contents, HOME, type Topic } from './docs.ts';
  import { t } from './i18n.svelte.ts';

  let { filter = '' }: { filter?: string } = $props();

  let toc: { key: string; title: string; topics: Topic[] }[] = $state([]);
  let failed = $state('');
  $effect(() => {
    import('./docs-files.ts')
      .then((m) => (toc = contents(m.topics)))
      .catch((e) => (failed = (e as Error).message));
  });

  const here = $derived(
    page.url.pathname.startsWith('/docs') ? page.url.pathname.replace(/^\/docs\/?/, '').replace(/\/+$/, '') || HOME : ''
  );
  const words = $derived(filter.trim().toLowerCase());
  const shown = $derived(
    toc
      .map((s) => ({
        ...s,
        topics: words ? s.topics.filter((tp) => `${tp.title} ${s.title}`.toLowerCase().includes(words)) : s.topics
      }))
      .filter((s) => s.topics.length)
  );

  // Sections closed by the reader; the open topic's stays open.
  let closed: string[] = $state([]);
  const toggle = (key: string, e: Event) => {
    const open = (e.currentTarget as HTMLDetailsElement).open;
    closed = open ? closed.filter((k) => k !== key) : [...new Set([...closed, key])];
  };
</script>

<nav class="docs-tree" aria-label={t('Documentation contents')}>
  <a class="docs-home" href="/docs" class:here={here === HOME} aria-current={here === HOME ? 'page' : undefined}
    >{t('Documentation')}</a
  >
  {#if failed}
    <p class="error">{failed}</p>
  {:else if !toc.length}
    <p class="muted">{t('Loading…')}</p>
  {:else if !shown.length}
    <p class="muted">{t('No topic matches the filter.')}</p>
  {/if}
  {#each shown as s (s.key)}
    <details
      class="nav-sec"
      open={!!words || !closed.includes(s.key) || s.topics.some((tp) => tp.id === here)}
      ontoggle={(e) => toggle(s.key, e)}
    >
      <summary class="nav-group">{s.title}</summary>
      <ul>
        {#each s.topics as tp (tp.id)}
          <li>
            <a href="/docs/{tp.id}" class:here={tp.id === here} aria-current={tp.id === here ? 'page' : undefined}
              >{tp.title}</a
            >
          </li>
        {/each}
      </ul>
    </details>
  {/each}
</nav>

<style>
  .docs-tree ul {
    list-style: none;
    margin: 0 0 0.4rem 0.35rem;
    padding: 0;
    border-left: 1px solid var(--line);
  }
  .docs-tree a {
    display: block;
    padding: 0.2rem 0.6rem;
    color: inherit;
    text-decoration: none;
    font-size: 0.86rem;
    border-left: 2px solid transparent;
    margin-left: -1px;
    border-radius: 0 4px 4px 0;
  }
  .docs-tree a:hover {
    color: var(--primary);
  }
  .docs-tree a.here {
    color: var(--primary);
    border-left-color: var(--primary);
    font-weight: 600;
  }
  .docs-home {
    margin: 0.1rem 0 0.4rem;
    font-weight: 600;
  }
</style>
