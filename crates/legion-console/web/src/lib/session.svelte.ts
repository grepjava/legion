import type { Alert, ConsoleSettings, KindInfo, LObject, Me, Plugin } from './api';
import { t } from './i18n.svelte.ts';
import { moved } from './prefs.svelte.ts';

export type ThemeMode = 'dark' | 'light' | 'system';
export type DensityMode = 'comfortable' | 'compact';

export interface WorkbenchTab {
  id: string;
  kind: 'logs' | 'terminal' | 'build' | 'events' | 'activity';
  title: string;
  namespace: string;
  name: string;
  targetKind?: string;
  object?: LObject;
}

function initialTheme(): ThemeMode {
  try {
    const saved = localStorage.getItem('color-scheme');
    if (saved === 'light' || saved === 'dark' || saved === 'system') return saved;
  } catch {
    // Storage unavailable.
  }
  return 'dark';
}

function initialDensity(): DensityMode {
  try {
    if (localStorage.getItem('legion.density') === 'compact') return 'compact';
  } catch {
    // Storage unavailable.
  }
  return 'comfortable';
}

/** Who is signed in, the kinds there are, and the namespace being looked at. */
export const session = $state({
  me: null as Me | null,
  kinds: [] as KindInfo[],
  /** Empty: every namespace the user may read. */
  namespace: '',
  /** The user's alerts, kept current while signed in. */
  alerts: [] as Alert[],
  /** Why the alerts could not be followed, if they could not. */
  alertsError: '',
  /** The console's settings: the banner alone until signed in. */
  settings: {} as ConsoleSettings,
  /** Plugins' pages in the namespaces the user reads (CONSOLE.md phase 6). */
  plugins: [] as Plugin[],
  /** UI color scheme override (`dark`, `light`, or `system`). */
  theme: initialTheme(),
  /** UI layout density (`comfortable` or `compact`). */
  density: initialDensity(),
  /** Docked bottom workbench tabs (logs, terminal shells, builds, events). */
  workbench: [] as WorkbenchTab[],
  activeTab: '',
  workbenchMinimized: false,
  paletteOpen: false
});

function applyThemeToDom(mode: ThemeMode) {
  if (typeof document === 'undefined') return;
  const meta = document.querySelector<HTMLMetaElement>('meta[name="color-scheme"]');
  if (meta) meta.content = mode === 'system' ? 'light dark' : mode;
}

function applyDensityToDom(density: DensityMode) {
  if (typeof document === 'undefined') return;
  if (density === 'compact') document.documentElement.dataset.density = 'compact';
  else delete document.documentElement.dataset.density;
}

if (typeof window !== 'undefined') {
  applyThemeToDom(session.theme);
  applyDensityToDom(session.density);
  window.addEventListener('storage', (e) => {
    if (e.key === 'color-scheme') {
      const next: ThemeMode =
        e.newValue === 'light' || e.newValue === 'dark' || e.newValue === 'system'
          ? e.newValue
          : 'dark';
      session.theme = next;
      applyThemeToDom(next);
    } else if (e.key === 'legion.density') {
      const next: DensityMode = e.newValue === 'compact' ? 'compact' : 'comfortable';
      session.density = next;
      applyDensityToDom(next);
    }
  });
}

export function setTheme(mode: ThemeMode) {
  session.theme = mode;
  applyThemeToDom(mode);
  try {
    localStorage.setItem('color-scheme', mode);
  } catch {
    // Kept for this page only.
  }
}

export function setDensity(density: DensityMode) {
  session.density = density;
  applyDensityToDom(density);
  try {
    if (density === 'compact') localStorage.setItem('legion.density', 'compact');
    else localStorage.removeItem('legion.density');
  } catch {
    // Kept for this page only.
  }
}

export function openWorkbench(tab: WorkbenchTab) {
  const existing = session.workbench.find((x) => x.id === tab.id);
  if (!existing) {
    session.workbench = [...session.workbench, tab];
  } else if (tab.object) {
    existing.object = tab.object;
  }
  session.activeTab = tab.id;
  session.workbenchMinimized = false;
}

export function closeWorkbench(id: string) {
  const idx = session.workbench.findIndex((x) => x.id === id);
  if (idx < 0) return;
  const next = session.workbench.filter((x) => x.id !== id);
  session.workbench = next;
  if (session.activeTab === id) {
    session.activeTab = next[Math.min(idx, next.length - 1)]?.id ?? '';
  }
}

/** The workbench's tabs in a new order: the one at `from` put at `to`. */
export function moveWorkbench(from: number, to: number) {
  session.workbench = moved(session.workbench, from, to);
}

/** The namespaces the user has a role in; for the admin, those listed. */
export function namespaces(adminList: string[]): string[] {
  const me = session.me;
  if (!me) return [];
  return me.all ? adminList : Object.keys(me.namespaces).sort();
}

/**
 * Why the user may not change objects in `namespace` (empty for the
 * cluster-wide kinds), or null when they may: a `view` user sees the
 * buttons, disabled with this as the reason. The API decides in the end.
 */
export function cannotWrite(namespace: string, kind = ''): string | null {
  return lacks(namespace, needed('write', kind));
}

/** Why the user may not read `kind` in `namespace` (a Secret takes `edit`),
 * or null when they may. */
export function cannotRead(namespace: string, kind = ''): string | null {
  return lacks(namespace, needed('read', kind));
}

const RANK = { view: 1, edit: 2, admin: 3 } as const;
type Role = keyof typeof RANK;

/** The role it takes to read or write a kind in a namespace, as the
 * manager's authz.rs `needed` says: an edit user saw RoleBindings'
 * buttons enabled that the API then refused. */
export function needed(verb: 'read' | 'write', kind: string): Role {
  if (verb === 'read') return kind === 'Secret' ? 'edit' : 'view';
  return kind === 'RoleBinding' ? 'admin' : 'edit';
}

function lacks(namespace: string, want: Role): string | null {
  const me = session.me;
  if (!me) return t('not signed in');
  if (me.all) return null;
  if (!namespace) return t('only an admin changes what is cluster-wide');
  const role = me.namespaces[namespace] as Role | undefined;
  if (role && RANK[role] >= RANK[want]) return null;
  return role
    ? t('your role in {namespace} is {role}; this takes {want}', { namespace, role, want })
    : t('you have no role in {namespace}', { namespace });
}

/**
 * A namespace the user may write `kind` in, for something new that has
 * none of its own: `chosen` (the top bar's) if they may write there, else
 * for the cluster admin `default`, else the first namespace they may write
 * in; null if there is none (`cannotWriteAnywhere()` says why). Forms fell
 * back on `default`, which a user without a role there may not write.
 */
export function writableNamespace(chosen = session.namespace, kind = ''): string | null {
  const me = session.me;
  if (!me) return null;
  if (chosen && !cannotWrite(chosen, kind)) return chosen;
  if (me.all) return 'default';
  return Object.keys(me.namespaces).sort().find((ns) => !cannotWrite(ns, kind)) ?? null;
}

/**
 * Where a new note (a Config, Notes.svelte) on an object goes: the
 * object's own namespace; for a cluster-wide one (a Node, a Namespace),
 * which has none, `default`, and only for the cluster admin, who alone may
 * read or change cluster-wide objects (authz.rs). Null when the user may
 * not add one; `cannotWrite(namespace, 'Config')` says why. (A Node's note
 * was offered to whoever might write in `default`.)
 */
export function noteNamespace(namespace: string): string | null {
  if (cannotWrite(namespace, 'Config')) return null;
  return namespace || 'default';
}

/** Why the user may write in no namespace at all, as for a page whose
 * namespace is in what it sends (Apply YAML); null if they may somewhere. */
export function cannotWriteAnywhere(): string | null {
  const me = session.me;
  if (!me) return t('not signed in');
  if (me.all) return null;
  const roles = Object.values(me.namespaces);
  if (roles.some((r) => r === 'edit' || r === 'admin')) return null;
  return roles.length ? t('your roles let you look, not change') : t('you have no role in any namespace');
}
