<script lang="ts">
  // The console's documentation, as an information centre: the contents
  // in the side bar's Docs tab (lib/DocsTree.svelte), the topic with what
  // is on it to its right, a search across every topic above. `?for=/path` opens the
  // topic for a console page (the top bar's help button), `?q=` searches.
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { contents, headings, HOME, neighbours, search, topicFor } from '#lib/docs.ts';
  import { topics } from '#lib/docs-files.ts';
  import Markdown from '#lib/Markdown.svelte';
  import { t } from '#lib/i18n.svelte.ts';

  const toc = contents(topics);
  const byId = new Map(topics.map((tp) => [tp.id, tp]));
  const sectionTitle = (key: string) => toc.find((s) => s.key === key)?.title ?? key;

  // The help button and F1 come with `?for=/the/page`: that page's topic,
  // shown as it is. A redirect to it was undone by the console writing the
  // namespace into the address just after, which left the Codex's home.
  const forPath = $derived(page.url.searchParams.get('for'));
  const forTopic = $derived(forPath === null ? null : topicFor(topics, forPath));
  const notFound = $derived(forPath !== null && !forTopic ? forPath : '');
  const id = $derived(forTopic?.id ?? (page.params.topic?.replace(/\/+$/, '') || HOME));
  const topic = $derived(byId.get(id) ?? null);
  const query = $derived(page.url.searchParams.get('q') ?? '');
  const hits = $derived(search(topics, query));
  const onThis = $derived(topic ? headings(topic.blocks) : []);
  const near = $derived(topic ? neighbours(topics, topic.id) : { prev: null, next: null });
  const related = $derived((topic?.related ?? []).map((r) => byId.get(r)).filter((r) => r !== undefined));
  // The console pages it documents that can be opened as they are.
  const opens = $derived((topic?.pages ?? []).filter((p) => !p.includes('*')));


  let typed = $state('');
  $effect(() => {
    typed = query;
  });
  function submit(e: SubmitEvent) {
    e.preventDefault();
    const q = typed.trim();
    goto(q ? `/docs/${id}?q=${encodeURIComponent(q)}` : `/docs/${id}`);
  }

</script>

<svelte:head><title>{topic ? `${topic.title} · ` : ''}{t('Codex')} · Legion</title></svelte:head>

<div class="docs-head">
  <nav class="crumbs" aria-label={t('Breadcrumb')}>
    <a href="/docs">{t('Codex')}</a>
    {#if topic && topic.id !== HOME}
      <span aria-hidden="true">›</span>
      <a href="/docs/{toc.find((s) => s.key === topic.section)?.topics[0]?.id ?? HOME}">{sectionTitle(topic.section)}</a>
      <span aria-hidden="true">›</span>
      <span aria-current="page">{topic.title}</span>
    {/if}
  </nav>
  <form class="docs-search" role="search" onsubmit={submit}>
    <input type="search" bind:value={typed} placeholder={t('Search the documentation')} aria-label={t('Search the documentation')} />
    <button type="submit">{t('Search')}</button>
  </form>
</div>

<div class="docs">

  <article class="docs-body">
    {#if notFound}
      <p class="banner">{t('There is no topic for {path} yet; here is where the documentation starts.', { path: notFound })}</p>
    {/if}
    {#if query}
      <h1>{t('Search results')}</h1>
      <p class="muted">
        {hits.length
          ? t('{n} topics with “{q}”', { n: hits.length, q: query })
          : t('No topic has every word of “{q}”.', { q: query })}
        <a href="/docs/{id}">{t('Clear the search')}</a>
      </p>
      <ol class="hits">
        {#each hits as h (h.topic.id)}
          <li>
            <a href="/docs/{h.topic.id}">{h.topic.title}</a>
            <span class="muted small">{sectionTitle(h.topic.section)}</span>
            <p>{h.snippet}</p>
          </li>
        {/each}
      </ol>
    {:else if topic}
      <h1>{topic.title}</h1>
      {#if topic.summary}<p class="lead">{topic.summary}</p>{/if}
      {#if opens.length}
        <p class="opens">
          {t('In the console:')}
          {#each opens as p, i (p)}{i ? ', ' : ' '}<a href={p}>{p}</a>{/each}
        </p>
      {/if}
      <Markdown blocks={topic.blocks} doc />
      {#if related.length}
        <section class="related">
          <h2>{t('Related topics')}</h2>
          <ul>
            {#each related as r (r.id)}
              <li><a href="/docs/{r.id}">{r.title}</a> <span class="muted">— {r.summary}</span></li>
            {/each}
          </ul>
        </section>
      {/if}
      <nav class="prev-next" aria-label={t('Previous and next topics')}>
        {#if near.prev}<a href="/docs/{near.prev.id}">← {near.prev.title}</a>{:else}<span></span>{/if}
        {#if near.next}<a href="/docs/{near.next.id}">{near.next.title} →</a>{/if}
      </nav>
    {:else}
      <h1>{t('No such topic')}</h1>
      <p>{t('There is no topic “{id}”. Look in the contents or search for it.', { id })}</p>
    {/if}
  </article>

  {#if topic && !query && onThis.length > 1}
    <nav class="docs-on" aria-label={t('On this page')}>
      <div class="muted small">{t('On this page')}</div>
      <ul>
        {#each onThis as h (h.id)}
          <li class:sub={h.level === 3}><a href="#{h.id}">{h.text}</a></li>
        {/each}
      </ul>
    </nav>
  {/if}
</div>

<style>
  .docs-head {
    display: flex;
    flex-wrap: wrap;
    gap: 0.75rem;
    align-items: center;
    justify-content: space-between;
    margin-bottom: 1rem;
  }
  .crumbs {
    display: flex;
    gap: 0.4rem;
    align-items: center;
    flex-wrap: wrap;
    font-size: 0.9rem;
  }
  .crumbs [aria-current] {
    color: var(--muted);
  }
  .docs-search {
    display: flex;
    gap: 0.4rem;
  }
  .docs-search input {
    width: min(22rem, 60vw);
  }
  .docs {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 13rem;
    gap: 1.5rem;
    align-items: start;
  }
  .docs-on {
    position: sticky;
    top: 4rem;
    max-height: calc(100vh - 5rem);
    overflow-y: auto;
    font-size: 0.88rem;
  }
  .docs-on ul,
  .hits {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .docs-on li {
    padding: 0.15rem 0;
  }
  .docs-on li.sub {
    padding-left: 0.75rem;
  }
  .docs-on a {
    color: inherit;
    text-decoration: none;
  }
  .docs-on a:hover {
    color: var(--primary);
  }
  .docs-body h1 {
    margin-top: 0;
  }
  .lead {
    font-size: 1.05rem;
    color: var(--muted);
    max-width: 52rem;
  }
  .opens {
    font-size: 0.9rem;
  }
  .related {
    margin-top: 2rem;
    max-width: 52rem;
  }
  .related h2 {
    font-size: 1.1rem;
  }
  .prev-next {
    display: flex;
    justify-content: space-between;
    gap: 1rem;
    margin-top: 2rem;
    padding-top: 0.75rem;
    border-top: 1px solid var(--line);
    max-width: 52rem;
  }
  .hits li {
    padding: 0.6rem 0;
    border-bottom: 1px solid var(--line);
  }
  .hits p {
    margin: 0.25rem 0 0;
  }
  .small {
    font-size: 0.82rem;
    margin-left: 0.4rem;
  }
  @media (max-width: 1100px) {
    .docs {
      grid-template-columns: minmax(0, 1fr);
    }
    .docs-on {
      display: none;
    }
  }
</style>
