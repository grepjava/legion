// The documentation's helpers and its topics: `npm test`. Besides the
// helpers, every console page must have a topic, and every link between
// topics must lead somewhere.
import { describe, expect, it } from 'vitest';
import { anchors, contents, headings, HOME, neighbours, search, snippet, topicFor, topicOf, type Topic } from './docs.ts';
import { topics } from './docs-files.ts';
import { parse, slug } from './markdown.ts';

const topic = (id: string, meta: string, body = 'Some text.') => topicOf(id, `---\n${meta}\n---\n${body}`)!;

describe('the Markdown a topic is written in', () => {
  it('reads a table, its alignment and a bar written in a cell', () => {
    const [b] = parse('| Column | What |\n|:---|---:|\n| `a` | one \\| two |\n| b |');
    expect(b.t).toBe('table');
    if (b.t !== 'table') return;
    expect(b.align).toEqual(['left', 'right']);
    expect(b.head.map((c) => c[0])).toEqual([
      { t: 'text', text: 'Column' },
      { t: 'text', text: 'What' }
    ]);
    expect(b.rows[0][0]).toEqual([{ t: 'code', text: 'a' }]);
    expect(b.rows[0][1]).toEqual([{ t: 'text', text: 'one | two' }]);
    // A short row is filled out to the header's width.
    expect(b.rows[1][1]).toEqual([]);
  });

  it('keeps a line with a bar but no divider under it a paragraph', () => {
    expect(parse('a | b\nc').map((b) => b.t)).toEqual(['p']);
  });

  it('makes a heading an anchor', () => {
    expect(slug('How to scale a Service?')).toBe('how-to-scale-a-service');
    expect(slug('  `legion.lead` label ')).toBe('legion-lead-label');
  });
});

describe('the documentation helpers', () => {
  const a = topic('observe/topology', 'title: Topology\nsummary: The map.\npages: /topology\norder: 20\nrelated: storage/volumes');
  const b = topic('observe/alerts', 'title: Alerts\npages: /alerts\norder: 10');
  const svc = topic('apps/services', 'title: Services\npages: /k/Service, /k/Service/*');
  const any = topic('apps/resources', 'title: Resources\npages: /k/*, /k/*/*');
  const plugin = topic('cluster/plugins', 'title: Plugins\npages: /plugins/*');
  const home = topic('start/index', 'title: Welcome');
  const all = [a, b, svc, any, plugin, home];

  it('reads a topic’s title, summary, pages, order and related topics', () => {
    expect(a).toMatchObject({
      id: 'observe/topology',
      section: 'observe',
      title: 'Topology',
      summary: 'The map.',
      pages: ['/topology'],
      order: 20,
      related: ['storage/volumes']
    });
    expect(topicOf('x/y', 'No title here.')).toBeNull();
  });

  it('orders the contents by section, then by order', () => {
    expect(contents(all).map((s) => [s.key, s.topics.map((t) => t.id)])).toEqual([
      ['start', ['start/index']],
      ['observe', ['observe/alerts', 'observe/topology']],
      ['apps', ['apps/resources', 'apps/services']],
      ['cluster', ['cluster/plugins']]
    ]);
    expect(neighbours(all, 'observe/alerts')).toEqual({ prev: home, next: a });
  });

  it('finds the topic for a console page, the most particular first', () => {
    expect(topicFor(all, '/topology')?.id).toBe('observe/topology');
    expect(topicFor(all, '/topology/')?.id).toBe('observe/topology');
    expect(topicFor(all, '/k/Service')?.id).toBe('apps/services');
    expect(topicFor(all, '/k/Service/shop/web')?.id).toBe('apps/services');
    expect(topicFor(all, '/k/Job')?.id).toBe('apps/resources');
    expect(topicFor(all, '/k/Job/shop/nightly')?.id).toBe('apps/resources');
    expect(topicFor(all, '/plugins/shop/grafana')?.id).toBe('cluster/plugins');
    expect(topicFor(all, '/nowhere')).toBeNull();
  });

  it('lists a topic’s headings with anchors, a repeated one numbered', () => {
    const t = topic('a/b', 'title: B', '## Tasks\n### How to scale\n#### Detail\n## Tasks');
    expect(headings(t.blocks)).toEqual([
      { level: 2, text: 'Tasks', id: 'tasks' },
      { level: 3, text: 'How to scale', id: 'how-to-scale' },
      { level: 2, text: 'Tasks', id: 'tasks-2' }
    ]);
  });

  it('searches for every word, the title counting most', () => {
    const x = topic('a/x', 'title: Volumes', 'Where data lives. A snapshot keeps it.');
    const y = topic('a/y', 'title: Backups', 'A snapshot of each volume is sent away.');
    expect(search([x, y], 'volume snapshot').map((h) => h.topic.id)).toEqual(['a/x', 'a/y']);
    expect(search([x, y], 'snapshot sent').map((h) => h.topic.id)).toEqual(['a/y']);
    expect(search([x, y], '  ')).toEqual([]);
    expect(snippet('a '.repeat(100) + 'needle', ['needle']).startsWith('…')).toBe(true);
  });
});

// The routes the console has, as paths topicFor is asked for.
const routes = Object.keys(import.meta.glob('../routes/**/+page.svelte')).map(
  (f) =>
    f
      .replace(/^\.\.\/routes/, '')
      .replace(/\/\+page\.svelte$/, '')
      .replace(/\[\.\.\.[^\]]+\]/g, '')
      .replace(/\[[^\]]+\]/g, 'x') || '/'
);
// Every kind the API serves (`legion get` names the same), each with a
// list page and its objects' pages.
const KINDS = [
  'Namespace',
  'Node',
  'Service',
  'Job',
  'CronJob',
  'Task',
  'Secret',
  'Config',
  'Volume',
  'NetworkPolicy',
  'Route',
  'RoleBinding',
  'ImagePolicy',
  'Build',
  'AlertReceiver',
  'BackupTarget',
  'GitRepo',
  'LogSink'
];
const byId = new Map(topics.map((t) => [t.id, t]));
const generic = (t: Topic | null) => !t || t.pages.every((p) => p.startsWith('/k/*'));

describe('the documentation built into the console', () => {
  it('has its landing topic', () => {
    expect(byId.has(HOME)).toBe(true);
  });

  it('documents every console page', () => {
    const missing = routes
      .filter((r) => !['/login', '/docs'].includes(r) && !r.startsWith('/docs/'))
      .map((r) => r.replace(/\/x(?=\/|$)/g, r.startsWith('/k/') ? '/Service' : '/x'))
      .filter((r) => !topicFor(topics, r));
    expect(missing).toEqual([]);
  });

  it('documents every kind, its list and its objects, apart from the generic pages', () => {
    const missing = KINDS.flatMap((k) => [`/k/${k}`, `/k/${k}/ns/name`]).filter((p) => generic(topicFor(topics, p)));
    expect(missing).toEqual([]);
  });

  it('links only to topics and anchors there are', () => {
    const bad: string[] = [];
    for (const t of topics) {
      for (const r of t.related) if (!byId.has(r)) bad.push(`${t.id}: related ${r}`);
      const links = JSON.stringify(t.blocks).matchAll(/"href":"\/docs\/([^"#?]*)(?:#([^"]*))?"/g);
      for (const [, id, hash] of links) {
        const to = byId.get(id.replace(/\/+$/, '') || HOME);
        if (!to) bad.push(`${t.id}: link to ${id}`);
        else if (hash && !anchors(to.blocks).includes(hash))
          bad.push(`${t.id}: link to ${id}#${hash}`);
      }
    }
    expect(bad).toEqual([]);
  });

  it('is linked to from the console only at topics and anchors there are', () => {
    const sources = import.meta.glob<string>(['../routes/**/*.svelte', './**/*.svelte', './**/*.ts'], {
      query: '?raw',
      import: 'default',
      eager: true
    });
    const bad: string[] = [];
    for (const [file, text] of Object.entries(sources)) {
      if (file.includes('/docs/') || file.endsWith('.test.ts')) continue;
      for (const [, id, hash] of text.matchAll(/["'`]\/docs\/([a-z-]+\/[a-z-]+)(?:#([a-z0-9-]+))?/g)) {
        const to = byId.get(id);
        if (!to) bad.push(`${file}: ${id}`);
        else if (hash && !anchors(to.blocks).includes(hash)) bad.push(`${file}: ${id}#${hash}`);
      }
    }
    expect(bad).toEqual([]);
  });

  it('gives every topic a summary and a section from the contents', () => {
    const sections = new Set(contents(topics).map((s) => s.key));
    expect(topics.filter((t) => !t.summary || !sections.has(t.section)).map((t) => t.id)).toEqual([]);
  });
});
