// What a Volume's driver lets the console do with its data, and how a move
// of its data goes: one place, so its page, its Data tab, the Volumes page
// and a list's row offer the same, as the managers allow it.
import type { LObject, Operation } from './api.ts';
import { t } from './i18n.svelte.ts';

/** A Volume's driver, `zfs` when the spec names none. */
export const driverOf = (v: LObject): string => String(v.spec?.driver ?? 'zfs');

/** Why a Volume's data has no ZFS snapshots, moves, replicas, backups or
 * restores from a backup file, or '' when it is ZFS. Only a ZFS dataset
 * has them; the managers refuse each for another driver (VolumeSpec::admit,
 * Volumes::backup). */
export function notZfs(v: LObject): string {
  const driver = driverOf(v);
  return driver === 'zfs'
    ? ''
    : t('Its data is on {driver} storage: snapshot, back it up and restore it where it is kept.', { driver });
}

/** Why a Volume's data cannot be moved to another node, or '' when it
 * can: only a ZFS dataset is on one node (spec.node is for ZFS only). */
export function cannotMove(v: LObject): string {
  const driver = driverOf(v);
  return driver === 'zfs'
    ? ''
    : t('Its data is on {driver} storage, not on a node: there is nothing to move.', { driver });
}

/** Why a backup of a Volume cannot be downloaded now, or '' when it can:
 * a ZFS Volume whose data is on a node (Volumes::backup). */
export function cannotBackUp(v: LObject): string {
  const other = notZfs(v);
  if (other) return other;
  if (v.status?.lost) return t('Lost with its node: there is no data to back up.');
  if (!v.status?.node) return t('No data yet: no task has used it.');
  return '';
}

/** Why a ZFS Volume's snapshots cannot be listed or taken now, or ''. */
export function cannotSnapshot(v: LObject): string {
  const other = notZfs(v);
  if (other) return other;
  if (v.status?.lost) return t('Volume node is lost; restore a backup first.');
  if (!v.status?.node) return t('Snapshots become available once the Volume is placed on a node.');
  return '';
}

/** A move of a Volume's data, as its status says it and the leader
 * follows it: under way (`phase` set), or ended lately (`op` ended). */
export interface VolumeMove {
  /** The node it moves to. */
  to: string;
  /** The node it moves from, when known. */
  from: string;
  /** The migration's phase while one is under way: `copying`, `copied`
   * or `finishing`; '' once its status no longer has one. */
  phase: string;
  /** Why the last attempt at the phase failed; it is tried again. */
  message: string;
  /** The leader's operation for it, if the console follows it. */
  op?: Operation;
}

const ofVolume = (v: LObject) => (o: Operation) =>
  o.kind === 'move' &&
  o.target?.kind === 'Volume' &&
  (o.target.namespace ?? '') === (v.metadata.namespace ?? '') &&
  o.target.name === v.metadata.name;

/** The node an operation's `what` says a move goes from and to
 * ("move Volume ns/name from n1 to n2"). */
function ends(op: Operation): { from: string; to: string } {
  const m = / from (\S+) to (\S+)$/.exec(op.what);
  return m ? { from: m[1], to: m[2] } : { from: '', to: '' };
}

/** How a move of `v`'s data goes: the one under way, from its status and
 * the leader's operation for it; else the last to end, of those the
 * leader still keeps (the last hour). Null when there is neither. */
export function volumeMove(v: LObject, ops: Operation[]): VolumeMove | null {
  const mine = ops.filter(ofVolume(v));
  const running = mine.find((o) => o.state === 'running');
  const m = v.status?.migration as { to: string; phase: string; message?: string } | undefined;
  if (m) {
    return {
      to: m.to,
      from: String(v.status?.node ?? '') || (running ? ends(running).from : ''),
      phase: m.phase,
      message: m.message ?? '',
      op: running
    };
  }
  // Switched over, its old copy still to drop; or ended.
  const op = running ?? [...mine].sort((a, b) => (b.endedMs ?? b.beganMs) - (a.endedMs ?? a.beganMs))[0];
  if (!op) return null;
  const { from, to } = ends(op);
  return { to, from, phase: '', message: '', op };
}

/** What a move's phase means, as the managers go through it (DESIGN.md
 * §4.3). */
export function movePhase(phase: string, to: string): string {
  switch (phase) {
    case 'copying':
      return t('Sending a full copy to {to} while its tasks run.', { to });
    case 'copied':
      return t('The copy is on {to}: its tasks stop next.', { to });
    case 'finishing':
      return t('Its tasks have stopped: sending what changed since the copy, then it is {to}’s.', { to });
    default:
      return '';
  }
}

/** A tone for a move: under way, done, or failed or called off. */
export function moveTone(m: VolumeMove): string {
  if (m.message) return 'bad';
  if (m.phase || m.op?.state === 'running') return 'wait';
  if (m.op?.state === 'succeeded') return 'good';
  return 'bad';
}
