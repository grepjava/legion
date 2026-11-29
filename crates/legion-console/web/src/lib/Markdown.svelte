<script lang="ts">
  // A note's Markdown as elements (lib/markdown.ts): never as HTML. Its
  // headings sit under the page's own, from h3 down; a help topic's
  // (`doc`) from h2, each with an anchor its contents link to.
  import { anchor } from '#lib/docs.ts';
  import { parse, plain, type Block, type Inline } from '#lib/markdown.ts';
  import Self from '#lib/Markdown.svelte';

  let { source = '', blocks, doc = false }: { source?: string; blocks?: Block[]; doc?: boolean } = $props();
  const tree = $derived(blocks ?? parse(source));
  // Each heading's anchor, as docs.ts's headings() gives them.
  const ids = $derived.by(() => {
    const seen = new Map<string, number>();
    return tree.map((b) => (doc && b.t === 'h' ? anchor(plain(b.children), seen) : undefined));
  });
  // A note in a topic: `> **Note:** …` and the like, coloured by its word.
  const noteKind = (b: Block) => {
    if (!doc || b.t !== 'quote') return '';
    const first = b.children[0];
    const lead = first?.t === 'p' && first.children[0]?.t === 'strong' ? plain(first.children[0].children) : '';
    return /^(important|warning|caution)/i.test(lead) ? 'warn' : /^(tip)/i.test(lead) ? 'tip' : lead ? 'note' : '';
  };
  const outside = (href: string) => !href.startsWith('/') && !href.startsWith('#');
</script>

{#snippet spans(xs: Inline[])}{#each xs as x, i (i)}{#if x.t === 'text'}{x.text}{:else if x.t === 'code'}<code
        >{x.text}</code
      >{:else if x.t === 'strong'}<strong>{@render spans(x.children)}</strong>{:else if x.t === 'em'}<em
        >{@render spans(x.children)}</em
      >{:else if x.t === 'link'}<a
        href={x.href}
        rel={outside(x.href) ? 'noopener noreferrer' : undefined}
        target={outside(x.href) ? '_blank' : undefined}>{@render spans(x.children)}</a
      >{/if}{/each}{/snippet}

<div class="md" class:doc>
  {#each tree as b, i (i)}
    {#if b.t === 'h' && doc}
      {#if b.level <= 2}<h2 id={ids[i]}>{@render spans(b.children)}</h2>
      {:else if b.level === 3}<h3 id={ids[i]}>{@render spans(b.children)}</h3>
      {:else}<h4 id={ids[i]}>{@render spans(b.children)}</h4>{/if}
    {:else if b.t === 'h'}
      {#if b.level === 1}<h3>{@render spans(b.children)}</h3>
      {:else if b.level === 2}<h4>{@render spans(b.children)}</h4>
      {:else if b.level === 3}<h5>{@render spans(b.children)}</h5>
      {:else}<h6>{@render spans(b.children)}</h6>{/if}
    {:else if b.t === 'p'}
      <p>{@render spans(b.children)}</p>
    {:else if b.t === 'quote'}
      <blockquote class={noteKind(b)}><Self blocks={b.children} /></blockquote>
    {:else if b.t === 'ul'}
      <ul>
        {#each b.items as it, j (j)}<li>{@render spans(it)}</li>{/each}
      </ul>
    {:else if b.t === 'ol'}
      <ol>
        {#each b.items as it, j (j)}<li>{@render spans(it)}</li>{/each}
      </ol>
    {:else if b.t === 'pre'}
      <pre><code>{b.text}</code></pre>
    {:else if b.t === 'table'}
      <div class="table-wrap">
        <table>
          <thead>
            <tr>
              {#each b.head as c, j (j)}<th style:text-align={b.align[j] || null}>{@render spans(c)}</th>{/each}
            </tr>
          </thead>
          <tbody>
            {#each b.rows as row, r (r)}
              <tr>
                {#each row as c, j (j)}<td style:text-align={b.align[j] || null}>{@render spans(c)}</td>{/each}
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}
      <hr />
    {/if}
  {/each}
</div>

<style>
  .md :global(:first-child) {
    margin-top: 0;
  }
  .md :global(:last-child) {
    margin-bottom: 0;
  }
  .md h3,
  .md h4,
  .md h5,
  .md h6 {
    margin: 0.75rem 0 0.35rem;
    font-size: 0.95rem;
  }
  .md h3 {
    font-size: 1.05rem;
  }
  .md p,
  .md ul,
  .md ol,
  .md pre,
  .md blockquote {
    margin: 0.4rem 0;
  }
  .md blockquote {
    border-left: 3px solid var(--line);
    padding-left: 0.75rem;
    color: var(--muted);
  }
  .md pre {
    overflow-x: auto;
    padding: 0.5rem 0.65rem;
    border-radius: 4px;
    background: var(--bg);
  }
  .md a {
    text-decoration: underline;
  }
  .md .table-wrap {
    overflow-x: auto;
    margin: 0.5rem 0;
  }
  .md table {
    border-collapse: collapse;
    font-size: 0.9em;
  }
  .md th,
  .md td {
    border: 1px solid var(--line);
    padding: 0.3rem 0.55rem;
    vertical-align: top;
    text-align: left;
  }
  .md th {
    background: var(--bg);
  }
  /* A help topic reads as a page: more room, larger headings. */
  .md.doc {
    line-height: 1.6;
    max-width: 52rem;
  }
  .md.doc h2,
  .md.doc h3,
  .md.doc h4 {
    scroll-margin-top: 4rem;
  }
  .md.doc h2 {
    margin: 1.6rem 0 0.5rem;
    padding-bottom: 0.25rem;
    border-bottom: 1px solid var(--line);
    font-size: 1.2rem;
  }
  .md.doc h3 {
    margin: 1.2rem 0 0.4rem;
    font-size: 1.05rem;
  }
  .md.doc h4 {
    margin: 1rem 0 0.35rem;
    font-size: 0.95rem;
  }
  .md.doc p,
  .md.doc ul,
  .md.doc ol,
  .md.doc pre,
  .md.doc blockquote {
    margin: 0.6rem 0;
  }
  .md.doc li + li {
    margin-top: 0.2rem;
  }
  .md.doc blockquote {
    color: inherit;
    padding: 0.45rem 0.8rem;
    border-radius: 4px;
    background: var(--bg);
  }
  .md.doc blockquote.note {
    border-left-color: var(--primary);
  }
  .md.doc blockquote.tip {
    border-left-color: var(--good);
  }
  .md.doc blockquote.warn {
    border-left-color: var(--wait);
  }
</style>
