<script lang="ts">
  // What a user can do to an object, as the CLI does it: edit, delete, and
  // each kind's own actions (scale, restart and roll back a Service; run
  // a CronJob now or suspend it; drain or promote a Node, move a Volume). For a user who may
  // only look, the buttons are there, disabled, with the reason.
  import { goto } from '$app/navigation';
  import { api, followStatus, removal, type LObject } from './api.ts';
  import { plural, scaling } from '#lib/kinds.ts';
  import { cannotWrite } from './session.svelte.ts';
  import { t } from './i18n.svelte.ts';
  import { ask } from './confirm.svelte.ts';
  import { cannotMove } from './volume.ts';
  import { busyWhile, toast } from './toast.svelte.ts';
  import Ico from './Ico.svelte';
  import {
    ArrowRightLeft,
    ArrowUpFromLine,
    Crown,
    ArrowDownToLine,
    CirclePause,
    CirclePlay,
    FilePenLine,
    Hammer,
    Play,
    RotateCw,
    Square,
    Trash2,
    Send,
    Undo2,
    Zap
  } from '@lucide/svelte';

  let { object, scoped }: { object: LObject; scoped: boolean } = $props();
  const kind = $derived(object.kind);
  const ns = $derived(object.metadata.namespace ?? '');
  const name = $derived(object.metadata.name);
  const why = $derived(cannotWrite(scoped ? '' : ns, kind));
  const label = $derived(`${kind} ${ns ? `${ns}/` : ''}${name}`);
  let error = $state('');
  let busy = $state(false);
  let replicas: number = $state(0);
  // Which manager leads, for a manager's page to offer to hand leadership
  // to it.
  let leader = $state('');
  $effect(() => {
    if (kind !== 'Node' || object.spec?.role !== 'manager') return;
    return followStatus((s) => (leader = s.leaderName ?? ''));
  });

  /** Scaled as asked; above one, a Service whose pod mounts a Volume (not
   * a stateful claim) is asked about first: its tasks would share that
   * data, which a database can't survive. */
  async function scale() {
    const shared = ((object.spec?.pod?.volumes ?? []) as { volume?: { name: string } }[])
      .map((v) => v.volume?.name)
      .filter((n): n is string => !!n);
    if (replicas > 1 && replicas > stored && shared.length) {
      const ok = await ask({
        message: t(
          'Scale {name} to {n}? Its tasks would share Volume {volumes}: fine for files only read, fatal for a database, which can\u2019t run twice over one data directory.',
          { name, n: replicas, volumes: shared.join(', ') }
        ),
        action: t('Scale'),
        danger: true
      });
      if (!ok) return;
    }
    return set(
      'replicas',
      replicas,
      t('{name} scaled to {n}', { name, n: replicas }),
      t('{name} already has {n}', { name, n: replicas })
    );
  }

  async function lead() {
    const ok = await ask(
      t(
        'Make {name} the leader? For about 20 s nothing is placed or changed while the leader hands over; no node goes down and running tasks carry on.',
        { name }
      ),
      { action: t('Lead') }
    );
    if (!ok) return;
    return act(async () => {
      const r = await api.lead(name);
      return t('{name} leads now (nothing written for {s} s)', { name: r.leader, s: (r.tookMs / 1000).toFixed(1) });
    });
  }
  let moveTo = $state('');
  let renameTo = $state('');

  // Follows the stored count, not every new status of the Service.
  const stored = $derived(Number(object.spec?.replicas ?? 0));
  // Only a count of its own is set here: a global Service runs a task per
  // node, an autoscaled one's autoscaler sets it.
  const how = $derived(scaling(object));
  $effect(() => {
    replicas = stored;
  });

  // Done, it says so in a toast; failed, here beside the buttons, until
  // the next try.
  async function act(what: () => Promise<string>) {
    busy = true;
    error = '';
    try {
      toast(await busyWhile(what));
    } catch (e) {
      error = (e as Error).message;
    } finally {
      busy = false;
    }
  }

  const set = (field: string, value: unknown, done: string, same: string) =>
    act(async () => ((await api.set(kind, ns, name, field, value)).changed ? done : same));

  // What goes with it, said before it goes.
  const consequences = (): Record<string, string> => ({
    Service: t('Its tasks are stopped and removed.'),
    Job: t('Its tasks are stopped and removed.'),
    CronJob: t('It makes no more runs.'),
    GitRepo: t('Automatic reconciliation stops; objects it already applied stay.'),
    LogSink: t('Agents stop shipping logs to this destination and clear its local spill buffer.'),
    Node: t('It leaves the cluster: its tasks are placed elsewhere, and it has to join again to come back.'),
    Volume: t('Its data is destroyed. The API refuses while a task uses it.'),
    Namespace: t('It is deleted only if it holds nothing: otherwise it is refused, saying what it holds. Delete with everything in it takes that too.')
  });

  // A namespace's kinds in the order they go with it: what runs first, its
  // Volumes' data last (crates/legion-manager/src/namespaces.rs ORDER).
  const CONTENTS = ['GitRepo', 'LogSink', 'CronJob', 'Job', 'Service', 'Route', 'NetworkPolicy', 'Build', 'Config', 'Secret', 'RoleBinding', 'Volume'];

  /** Deletes a namespace with everything in it, once what goes has been
   * said and its name typed. */
  async function removeWithContents() {
    let held: string[] = [];
    try {
      const lists = await Promise.all(CONTENTS.map((k) => api.list(k, name).then((r) => [k, r.objects] as const)));
      held = lists
        .filter(([, objects]) => objects.length)
        .map(([k, objects]) => {
          const names = objects.map((o) => o.metadata.name).sort().join(', ');
          return k === 'Volume'
            ? t('{n} Volumes, their data destroyed: {names}', { n: objects.length, names })
            : t('{n} {kinds}: {names}', { n: objects.length, kinds: plural(k), names });
        });
    } catch (e) {
      toast((e as Error).message, true);
      return;
    }
    const message = held.length
      ? t('Delete namespace {name} with everything in it? {what}. Its workloads go first, its Volumes last; replicas and backups at a target stay.', {
          name,
          what: held.join('; ')
        })
      : t('Delete namespace {name}? It holds nothing.', { name });
    if (!(await ask(message, { action: t('Delete everything'), danger: true, typed: name }))) return;
    await act(async () => {
      await api.removeNamespaceWithContents(name);
      await goto('/k/Namespace');
      return t('Namespace {name} deleted with everything in it', { name });
    });
  }

  async function remove() {
    const consequence = consequences()[kind];
    const ask_ = consequence
      ? t('Delete {label}? {consequence}', { label, consequence })
      : t('Delete {label}?', { label });
    // What can't be come back from asks for its name typed.
    const lasting = ['Volume', 'Namespace', 'Node'].includes(kind);
    // A node's removal and a Service's deletion are checked first.
    const check = removal(kind, ns, name);
    if (!(await ask(ask_, { action: t('Delete'), typed: lasting ? name : undefined, check }))) return;
    await act(async () => {
      await api.remove(kind, ns, name, object.metadata.version);
      await goto(`/k/${kind}`);
      return t('{label} deleted', { label });
    });
  }

  async function availability(to: 'active' | 'pause' | 'drain') {
    const done = {
      active: t('{name} activated', { name }),
      pause: t('{name} paused', { name }),
      drain: t('{name} draining', { name })
    }[to];
    if (
      to === 'drain' &&
      !(await ask(t('Drain {name}? Its tasks move to other nodes.', { name }), {
        action: t('Drain'),
        check: [{ change: 'drain', node: name }]
      }))
    )
      return;
    return set('availability', to, done, t('{name} is already {to}', { name, to }));
  }

  async function role(to: 'manager' | 'worker') {
    const what =
      to === 'manager'
        ? t('Promote {name} to a manager? Its daemon takes the role up and starts again.', { name })
        : t('Demote {name} to a worker? Its daemon takes the role up and starts again.', { name });
    // A demotion is checked first: what it leaves the managers with (an
    // election if it leads, fewer than three voters), as a drain is.
    const check = to === 'worker' ? [{ change: 'demote' as const, node: name }] : undefined;
    if (!(await ask(what, { action: to === 'manager' ? t('Promote') : t('Demote'), check }))) return;
    return act(async () => {
      await api.nodeRole(name, to);
      return to === 'manager' ? t('{name} becomes a manager', { name }) : t('{name} becomes a worker', { name });
    });
  }

  async function renameNode() {
    const target = renameTo.trim();
    if (!target || target === name) return;
    const ok = await ask(
      t(
        'Rename {name} to {target}? Cluster references are rewritten, its certificate is reissued, and its daemon restarts in place while running pods carry on.',
        { name, target }
      ),
      { action: t('Rename') }
    );
    if (!ok) return;
    return act(async () => {
      await api.nodeRename(name, target);
      renameTo = '';
      return t('{name} renaming to {target}', { name, target });
    });
  }
</script>

<div class="actions">
  {#if why}
    <button disabled title={why}><Ico icon={FilePenLine} size={14} />{t('Edit YAML')}</button>
  {:else}
    <a
      class="button"
      href="/apply?kind={encodeURIComponent(kind)}&namespace={encodeURIComponent(ns)}&name={encodeURIComponent(name)}"
      ><Ico icon={FilePenLine} size={14} />{t('Edit YAML')}</a
    >
  {/if}

  {#if kind === 'Service'}
    <button
      disabled={!!why}
      title={why ?? ''}
      onclick={() =>
        goto(`/build?namespace=${encodeURIComponent(ns)}&service=${encodeURIComponent(name)}`)}
      ><Ico icon={Hammer} size={14} />{t('Build a new image')}</button
    >
    {#if how.by === 'count'}
      <span class="group">
        <label class="inline-label"
          ><span class="muted">{t('Replicas')}</span>
          <input type="number" min="0" bind:value={replicas} disabled={!!why} /></label
        >
        <button
          disabled={!!why || busy}
          title={why ?? ''}
          onclick={scale}
          >{t('Scale')}</button
        >
      </span>
    {:else if how.by === 'auto'}
      <span class="muted">{t('Autoscaled, {min} to {max} tasks', { min: how.min, max: how.max })}</span>
    {/if}
    <button
      disabled={!!why || busy || !object.status?.update}
      title={why ?? (object.status?.update ? t('Back to the spec before the latest update') : t('No update to roll back'))}
      onclick={async () =>
        (await ask(t('Roll {name} back to the spec before its latest update?', { name }), { action: t('Roll back') })) &&
        act(async () => (await api.rollback(ns, name)).message)}><Ico icon={Undo2} size={14} />{t('Roll back')}</button
    >
    <button
      disabled={!!why || busy}
      title={why ?? t('New tasks on the same spec, replacing these as an update does')}
      onclick={async () =>
        (await ask(t('Restart {name}? Its tasks are replaced, as an update replaces them.', { name }), {
          action: t('Restart')
        })) &&
        act(async () => (await api.restart(ns, name)).message)}><Ico icon={RotateCw} size={14} />{t('Restart')}</button
    >
    <button
      disabled={!!why || busy}
      title={why ??
        (object.spec?.stopped
          ? t('Run its tasks again, as the spec says')
          : t('No tasks until it is started; the spec stays'))}
      onclick={async () =>
        object.spec?.stopped
          ? set('stopped', false, t('{name} started', { name }), t('{name} already started', { name }))
          : (await ask(t('Stop {name}? Its tasks go until it is started.', { name }), { action: t('Stop') })) &&
            set('stopped', true, t('{name} stopped', { name }), t('{name} already stopped', { name }))}
      ><Ico icon={object.spec?.stopped ? Play : Square} size={14} />{object.spec?.stopped ? t('Start') : t('Stop')}</button
    >
    <button
      disabled={!!why || busy || (!!object.spec?.stopped && !object.spec?.paused)}
      title={why ??
        (object.spec?.paused
          ? t('Let its tasks go on where they were')
          : object.spec?.stopped
            ? t('Stopped: it has no tasks to pause')
            : t('Freeze its tasks where they are, out of its endpoints, until resumed'))}
      onclick={async () =>
        object.spec?.paused
          ? set('paused', false, t('{name} resumed', { name }), t('{name} already resumed', { name }))
          : (await ask(t('Pause {name}? Its tasks are frozen and out of its endpoints until it is resumed.', { name }), {
              action: t('Pause')
            })) &&
            set('paused', true, t('{name} paused', { name }), t('{name} already paused', { name }))}
      ><Ico icon={object.spec?.paused ? CirclePlay : CirclePause} size={14} />{object.spec?.paused ? t('Resume') : t('Pause')}</button
    >
  {:else if kind === 'AlertReceiver'}
    <button
      disabled={!!why || busy}
      title={why ?? t('Sends a test through it now, as it sends alerts')}
      onclick={() =>
        act(async () => {
          await api.testReceiver(name);
          return t('{name} took the test', { name });
        })}><Ico icon={Send} size={14} />{t('Send a test')}</button
    >
  {:else if kind === 'CronJob'}
    <button
      disabled={!!why || busy}
      title={why ?? t('A run now, outside its schedule')}
      onclick={() => act(async () => (await api.runNow(ns, name)).message)}><Ico icon={Zap} size={14} />{t('Run now')}</button
    >
    <button
      disabled={!!why || busy}
      title={why ?? ''}
      onclick={() =>
        object.spec?.suspend
          ? set('suspend', false, t('{name} resumed', { name }), t('{name} already resumed', { name }))
          : set('suspend', true, t('{name} suspended', { name }), t('{name} already suspended', { name }))}
      ><Ico icon={object.spec?.suspend ? CirclePlay : CirclePause} size={14} />{object.spec?.suspend ? t('Resume') : t('Suspend')}</button
    >
  {:else if kind === 'Secret' && object.spec?.external}
    <button
      disabled={!!why || busy}
      title={why ?? t('Fetch or re-decrypt this external Secret immediately')}
      onclick={() => act(async () => (await api.syncSecret(ns, name)).message)}><Ico icon={RotateCw} size={14} />{t('Sync now')}</button
    >
  {:else if kind === 'GitRepo'}
    <button
      disabled={!!why || busy}
      title={why ?? t('Fetch and reconcile immediately, checking and healing drift')}
      onclick={() => act(async () => (await api.syncGitRepo(ns, name)).message)}><Ico icon={RotateCw} size={14} />{t('Sync now')}</button
    >
    <button
      disabled={!!why || busy}
      title={why ?? ''}
      onclick={() =>
        object.spec?.suspend
          ? set('suspend', false, t('{name} resumed', { name }), t('{name} already resumed', { name }))
          : set('suspend', true, t('{name} suspended', { name }), t('{name} already suspended', { name }))}
      ><Ico icon={object.spec?.suspend ? CirclePlay : CirclePause} size={14} />{object.spec?.suspend ? t('Resume') : t('Suspend')}</button
    >
  {:else if kind === 'Node'}
    {@const now = object.spec?.availability ?? 'active'}
    <span class="group">
      {#each ['active', 'pause', 'drain'] as const as to (to)}
        <button disabled={!!why || busy || now === to} title={why ?? ''} onclick={() => availability(to)}
          ><Ico icon={{ active: Play, pause: CirclePause, drain: ArrowRightLeft }[to]} size={14} />{{ active: t('Activate'), pause: t('Pause'), drain: t('Drain') }[to]}</button
        >
      {/each}
    </span>
    {#if object.spec?.role === 'manager'}
      {#if leader && leader !== name}
        <button disabled={!!why || busy} title={why ?? ''} onclick={lead}><Ico icon={Crown} size={14} />{t('Lead')}</button>
      {/if}
      <button disabled={!!why || busy} title={why ?? ''} onclick={() => role('worker')}><Ico icon={ArrowDownToLine} size={14} />{t('Demote')}</button>
    {:else}
      <button disabled={!!why || busy} title={why ?? ''} onclick={() => role('manager')}><Ico icon={ArrowUpFromLine} size={14} />{t('Promote')}</button>
    {/if}
    <span class="group">
      <input
        placeholder={t('new name')}
        bind:value={renameTo}
        aria-label={t('Rename node to')}
        disabled={!!why || busy}
      />
      <button
        disabled={!!why || busy || !renameTo.trim() || renameTo.trim() === name}
        title={why ?? t('Renames this node in place without stopping its running pods')}
        onclick={renameNode}
        ><Ico icon={FilePenLine} size={14} />{t('Rename')}</button
      >
    </span>
  {:else if kind === 'Volume'}
    {@const unmovable = cannotMove(object)}
    <span class="group">
      <input placeholder={t('node')} bind:value={moveTo} aria-label={t('Move to node')} disabled={!!why || !!unmovable} title={unmovable} />
      <button
        disabled={!!why || !!unmovable || busy || !moveTo}
        title={why ?? (unmovable || t('Moves its data to that node, stopping its tasks meanwhile'))}
        onclick={async () =>
          (await ask(t('Move {name} to {node}? Its tasks stop while its data moves.', { name, node: moveTo }), {
            action: t('Move'),
            danger: true,
            check: [{ change: 'move-volume', namespace: ns, volume: name, node: moveTo }]
          })) &&
          set(
            'node',
            moveTo,
            t('{name} moves to {node}', { name, node: moveTo }),
            t('{name} is already asked to be on {node}', { name, node: moveTo })
          )}
        ><Ico icon={ArrowRightLeft} size={14} />{t('Move')}</button
      >
    </span>
  {/if}

  <button class="danger" disabled={!!why || busy} title={why ?? ''} onclick={remove}><Ico icon={Trash2} size={14} />{t('Delete')}</button>
  {#if kind === 'Namespace'}
    <button class="danger" disabled={!!why || busy} title={why ?? ''} onclick={removeWithContents}
      ><Ico icon={Trash2} size={14} />{t('Delete with everything in it')}</button
    >
  {/if}
</div>
{#if why}<p class="muted">{t('Read only: {why}.', { why })}</p>{/if}
{#if error}<p class="error" role="alert">{error}</p>{/if}
