/** A kind's name for many of it: Services, NetworkPolicies. */
export function plural(kind: string): string {
  if (/[^aeiou]y$/.test(kind)) return kind.slice(0, -1) + 'ies';
  if (/(s|x|ch|sh)$/.test(kind)) return kind + 'es';
  return kind + 's';
}

/** How a Service's task count is set: by its `replicas` (`count`), by its
 * autoscaler between `min` and `max` (`auto`; `replicas` is only where it
 * starts), or not at all (`none`, a global one: a task per node, which the
 * API refuses a count for). The console offered Scale for all three. */
export function scaling(s: { spec?: Record<string, any> }): { by: 'count' | 'auto' | 'none'; min: number; max: number } {
  const spec = s.spec ?? {};
  if (spec.mode === 'global') return { by: 'none', min: 0, max: 0 };
  const a = spec.autoscale as { min?: number; max?: number } | undefined;
  if (a) return { by: 'auto', min: Number(a.min ?? 1), max: Number(a.max ?? a.min ?? 1) };
  return { by: 'count', min: 0, max: Infinity };
}

/** The kinds the managers work events out for (legion_api::event::KINDS;
 * pure.test.ts checks the two agree). Only these have an Events tab and a
 * row's "Lately": a Route's or a NetworkPolicy's opened on one always
 * empty, and a CronJob's runs were nowhere. */
export const EVENT_KINDS = ['Task', 'Service', 'Job', 'CronJob', 'Node', 'Volume', 'Build', 'GitRepo'];
