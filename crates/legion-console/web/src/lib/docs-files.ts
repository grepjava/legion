// The help topics, built into the console: every src/docs/<section>/*.md.
// Only the docs page imports this, so the rest of the console does not
// carry them.
import { loadTopics } from './docs.ts';

const files = import.meta.glob<string>('../docs/**/*.md', { query: '?raw', import: 'default', eager: true });

export const topics = loadTopics(files);
