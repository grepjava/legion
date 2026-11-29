// The console's documentation: a topic per Markdown file under src/docs,
// `<section>/<name>.md`, built into the console. Each starts with a few
// `key: value` lines between `---` lines: its title, a sentence saying
// what it is for, the console pages it documents (so a page's help button
// finds it), its place in its section and the topics related to it.
// Pure, apart from loading the files, so `npm test` checks it.
import { parse, plain, slug, type Block } from './markdown.ts';

export type Topic = {
  /** `<section>/<name>`, and its address under /docs. */
  id: string;
  section: string;
  title: string;
  summary: string;
  /** The console paths it documents: `/topology`, `/k/Service` for a
   * kind's list, `/k/Service/*` for its objects' pages. */
  pages: string[];
  order: number;
  related: string[];
  blocks: Block[];
  /** Its text, marks dropped, to search. */
  text: string;
};

/** The sections, in the order the contents give them. */
export const SECTIONS: { key: string; title: string }[] = [
  { key: 'start', title: 'Getting started' },
  { key: 'observe', title: 'Observing the cluster' },
  { key: 'apps', title: 'Applications' },
  { key: 'create', title: 'Creating workloads' },
  { key: 'storage', title: 'Storage and images' },
  { key: 'network', title: 'Network' },
  { key: 'config', title: 'Configuration and access' },
  { key: 'cluster', title: 'Running the cluster' },
  { key: 'concepts', title: 'Concepts' },
  { key: 'reference', title: 'Reference' }
];

/** The page the docs open on. */
export const HOME = 'start/index';

/** A topic from its file's text; null when it has no title. */
export function topicOf(id: string, source: string): Topic | null {
  const text = source.replace(/\r\n?/g, '\n');
  const m = /^---\n([\s\S]*?)\n---\n?/.exec(text);
  const meta: Record<string, string> = {};
  for (const line of (m?.[1] ?? '').split('\n')) {
    const kv = /^(\w+):\s*(.*)$/.exec(line);
    if (kv) meta[kv[1]] = kv[2].trim();
  }
  if (!meta.title) return null;
  const list = (s = '') =>
    s
      .split(',')
      .map((x) => x.trim())
      .filter(Boolean);
  const blocks = parse(m ? text.slice(m[0].length) : text);
  return {
    id,
    section: id.split('/')[0],
    title: meta.title,
    summary: meta.summary ?? '',
    pages: list(meta.pages),
    order: Number(meta.order ?? 1000),
    related: list(meta.related),
    blocks,
    text: blocksText(blocks)
  };
}

function blocksText(blocks: Block[]): string {
  return blocks
    .map((b) => {
      switch (b.t) {
        case 'h':
        case 'p':
          return plain(b.children);
        case 'quote':
          return blocksText(b.children);
        case 'ul':
        case 'ol':
          return b.items.map(plain).join('\n');
        case 'pre':
          return b.text;
        case 'table':
          return [b.head, ...b.rows].map((r) => r.map(plain).join(' ')).join('\n');
        default:
          return '';
      }
    })
    .join('\n');
}

/** Topics by section, each section's in order, then by title. */
export function contents(topics: Topic[]): { key: string; title: string; topics: Topic[] }[] {
  const known = new Set(SECTIONS.map((s) => s.key));
  const extra = [...new Set(topics.map((t) => t.section))].filter((s) => !known.has(s)).sort();
  return [...SECTIONS, ...extra.map((key) => ({ key, title: key }))]
    .map((s) => ({
      ...s,
      topics: topics
        .filter((t) => t.section === s.key)
        .sort((a, b) => a.order - b.order || a.title.localeCompare(b.title))
    }))
    .filter((s) => s.topics.length);
}

/** A topic's headings, for its "On this page" list: the second and third
 * levels, each with its anchor (numbered when one repeats). */
export function headings(blocks: Block[]): { level: 2 | 3; text: string; id: string }[] {
  const seen = new Map<string, number>();
  const out: { level: 2 | 3; text: string; id: string }[] = [];
  for (const b of blocks) {
    if (b.t !== 'h') continue;
    const id = anchor(plain(b.children), seen);
    if (b.level === 2 || b.level === 3) out.push({ level: b.level, text: plain(b.children), id });
  }
  return out;
}

/** Every heading's anchor, in order. */
export function anchors(blocks: Block[]): string[] {
  const seen = new Map<string, number>();
  return blocks.flatMap((b) => (b.t === 'h' ? [anchor(plain(b.children), seen)] : []));
}

/** A heading's anchor, `-2`, `-3` after the first with the same one. */
export function anchor(text: string, seen: Map<string, number>): string {
  const base = slug(text) || 'section';
  const n = (seen.get(base) ?? 0) + 1;
  seen.set(base, n);
  return n === 1 ? base : `${base}-${n}`;
}

/** The topic documenting a console path: one naming it exactly, else one
 * whose pattern matches it (`*` a path part), the longest first. */
export function topicFor(topics: Topic[], path: string): Topic | null {
  const parts = path.replace(/\/+$/, '').split('/');
  let best: { t: Topic; score: number } | null = null;
  for (const t of topics) {
    for (const p of t.pages) {
      const pat = p.replace(/\/+$/, '').split('/');
      // A trailing `*` stands for the rest of the path, however long.
      const rest = pat[pat.length - 1] === '*' && pat.length > 1;
      if (rest ? parts.length < pat.length : parts.length !== pat.length) continue;
      if (!pat.every((x, i) => x === '*' || x === parts[i])) continue;
      const score = pat.filter((x) => x !== '*').length * 10 - (rest ? 1 : 0) + (pat.length === parts.length ? 1 : 0);
      if (!best || score > best.score) best = { t, score };
    }
  }
  return best?.t ?? null;
}

export type Hit = { topic: Topic; snippet: string; score: number };

/** The topics with every word of `query`, best first: a word in the title
 * counts most, then in the summary, then in the text. Each with the text
 * around its first match. */
export function search(topics: Topic[], query: string, limit = 30): Hit[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  const hits: Hit[] = [];
  for (const t of topics) {
    const title = t.title.toLowerCase();
    const summary = t.summary.toLowerCase();
    const text = t.text.toLowerCase();
    let score = 0;
    let all = true;
    for (const w of words) {
      const s = (title.includes(w) ? 10 : 0) + (summary.includes(w) ? 4 : 0) + Math.min(5, count(text, w));
      if (!s) {
        all = false;
        break;
      }
      score += s;
    }
    if (all) hits.push({ topic: t, score, snippet: snippet(t.text, words) || t.summary });
  }
  return hits.sort((a, b) => b.score - a.score || a.topic.title.localeCompare(b.topic.title)).slice(0, limit);
}

function count(text: string, w: string): number {
  let n = 0;
  for (let i = text.indexOf(w); i >= 0; i = text.indexOf(w, i + w.length)) n++;
  return n;
}

/** About 160 characters of `text` around the first of `words` found. */
export function snippet(text: string, words: string[]): string {
  const flat = text.replace(/\s+/g, ' ');
  const low = flat.toLowerCase();
  const at = words.map((w) => low.indexOf(w)).filter((i) => i >= 0);
  if (!at.length) return '';
  const i = Math.min(...at);
  const from = Math.max(0, i - 60);
  const to = Math.min(flat.length, i + 100);
  return `${from > 0 ? '…' : ''}${flat.slice(from, to).trim()}${to < flat.length ? '…' : ''}`;
}

/** The topics before and after `id` in the contents' order. */
export function neighbours(topics: Topic[], id: string): { prev: Topic | null; next: Topic | null } {
  const flat = contents(topics).flatMap((s) => s.topics);
  const i = flat.findIndex((t) => t.id === id);
  return { prev: i > 0 ? flat[i - 1] : null, next: i >= 0 && i < flat.length - 1 ? flat[i + 1] : null };
}

/** The topics built into the console. */
export function loadTopics(files: Record<string, string>): Topic[] {
  return Object.entries(files)
    .map(([path, source]) => topicOf(path.replace(/^.*\/docs\//, '').replace(/\.md$/, ''), source))
    .filter((t): t is Topic => t !== null);
}
