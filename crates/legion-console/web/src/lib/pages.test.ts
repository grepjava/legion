// The command palette's pages: every page the console has, listed once:
// `npm test`.
import { describe, expect, it } from 'vitest';
import { consolePages } from './pages.ts';

// The console's pages that take no part of the address (those that do
// are an object's, reached from its list).
const routes = Object.keys(import.meta.glob('../routes/**/+page.svelte'))
  .map((f) => f.replace(/^\.\.\/routes/, '').replace(/\/\+page\.svelte$/, '') || '/')
  .map((r) => r.replace(/\/\[\.\.\.[^\]]+\]$/, ''))
  .filter((r) => !r.includes('[') && r !== '/login');

describe('the command palette', () => {
  it('lists every page of the console, once', () => {
    const hrefs = consolePages().map((p) => p.href);
    expect(routes.filter((r) => !hrefs.includes(r))).toEqual([]);
    expect(new Set(hrefs).size).toBe(hrefs.length);
  });

  it('gives a page its g chord', () => {
    expect(consolePages().find((p) => p.href === '/topology')?.detail).toMatch(/^g t · /);
    expect(consolePages().find((p) => p.href === '/docs')?.detail).toMatch(/^g h · /);
  });
});
