<script lang="ts">
  // A Volume's data moving to another node, on its page's Details: where
  // to, the phase its status gives and what that means, the stage and the
  // bytes sent as the leader follows it, and how it ended (moved, failed
  // or called off) while the leader still keeps it. Its old copies still
  // to drop, too.
  import type { LObject } from './api.ts';
  import { activity, MOVE_STAGES, sent, took } from './activity.svelte.ts';
  import { t } from './i18n.svelte.ts';
  import { movePhase, moveTone, volumeMove } from './volume.ts';

  let { volume }: { volume: LObject } = $props();
  const move = $derived(volumeMove(volume, activity.ops));
  const leftovers = $derived((volume.status?.leftovers ?? []) as string[]);
  const reached = (stage: string) => (move?.op?.stages ?? []).some((s) => s.stage === stage);
  // Durations of what runs move on.
  let now = $state(Date.now());
  $effect(() => {
    const id = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(id);
  });
  const heading = $derived.by(() => {
    if (!move) return '';
    if (move.phase || move.op?.state === 'running') return t('Moving to {to}', { to: move.to });
    switch (move.op?.state) {
      case 'succeeded':
        return t('Moved to {to}', { to: move.to });
      case 'cancelled':
        return t('Move to {to} called off', { to: move.to });
      default:
        return t('Move to {to} failed', { to: move.to });
    }
  });
</script>

{#if move}
  <section class="card move" data-move aria-label={t('Move of its data')}>
    <p class="head">
      <span class="state {moveTone(move)}">{move.phase || move.op?.state || ''}</span>
      <strong>{heading}</strong>
      {#if move.from}
        <span class="muted">{t('from {from}', { from: move.from })}</span>
      {/if}
      {#if move.op}
        <span class="muted">
          {move.op.endedMs
            ? t('ended {when}, after {took}', {
                when: new Date(move.op.endedMs).toLocaleTimeString(),
                took: took(move.op.endedMs - move.op.beganMs)
              })
            : t('for {took}', { took: took(now - move.op.beganMs) })}
        </span>
      {/if}
    </p>
    {#if move.phase}<p>{movePhase(move.phase, move.to)}</p>{/if}
    {#if move.message}
      <p class="error" role="alert">{t('The last attempt failed: {why}. It is tried again.', { why: move.message })}</p>
    {/if}
    {#if move.op}
      <ol class="stages" aria-label={t('Stages')}>
        {#each MOVE_STAGES as s (s)}
          <li
            class:now={move.op.stage === s && move.op.state === 'running'}
            class:past={reached(s) && move.op.stage !== s}
            class:last={move.op.stage === s && move.op.state !== 'running'}
            aria-current={move.op.stage === s ? 'step' : undefined}
          >
            {s}
          </li>
        {/each}
      </ol>
      {#if move.op.bytes}<p class="muted">{t('{bytes} sent', { bytes: sent(move.op.bytes) })}</p>{/if}
      {#if move.op.state !== 'running' && move.op.message}
        <p class={move.op.state === 'succeeded' ? 'muted' : 'error'}>{move.op.message}</p>
      {/if}
    {:else if move.phase}
      <p class="muted">{t('The leader’s stages and bytes sent show here once the console follows its activity.')}</p>
    {/if}
  </section>
{/if}
{#if leftovers.length && !move?.phase}
  <p class="card move muted" data-leftovers>
    {t('Its old copy is still on {nodes}: the leader drops it.', { nodes: leftovers.join(', ') })}
  </p>
{/if}

<style>
  .move {
    margin-bottom: 1rem;
  }
  .move p {
    margin: 0 0 0.35rem;
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.25rem 0.6rem;
  }
  .stages {
    display: flex;
    flex-wrap: wrap;
    gap: 0.15rem;
    list-style: none;
    margin: 0 0 0.35rem;
    padding: 0;
    font-size: 0.8rem;
  }
  .stages li {
    color: var(--muted);
    padding: 0 0.3rem;
    border-radius: 4px;
    border: 1px solid transparent;
  }
  .stages li.past {
    color: var(--text);
  }
  .stages li.now {
    color: var(--wait);
    border-color: currentColor;
    font-weight: 600;
  }
  .stages li.last {
    color: var(--text);
    border-color: var(--line);
    font-weight: 600;
  }
</style>
