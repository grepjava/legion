<script lang="ts">
  // Live traffic-control panel for a Route's Details tab: interactive weighted
  // canary sliders, quick split presets, one-click promote / abort, plus a
  // structured view of canary match rules, path rewrites, rate limits, CORS
  // and custom response headers.
  import { api, type LObject } from '#lib/api.ts';
  import { ask } from '#lib/confirm.svelte.ts';
  import { t } from '#lib/i18n.svelte.ts';
  import { promoteRouteBackend, routeBackends, withRouteBackends } from '#lib/route.ts';
  import { cannotWrite } from '#lib/session.svelte.ts';
  import { toast } from '#lib/toast.svelte.ts';
  import { toYaml } from '#lib/yaml.ts';

  let { route }: { route: LObject } = $props();

  const ns = $derived(route.metadata.namespace ?? '');
  const name = $derived(route.metadata.name);
  const spec = $derived((route.spec ?? {}) as Record<string, unknown>);
  const backends = $derived(routeBackends(spec));
  const isWeighted = $derived(Array.isArray(spec.backends) && backends.length > 0);
  const why = $derived(cannotWrite(ns, 'Route'));

  let draftWeights: number[] = $state([]);
  let busy = $state(false);
  let error = $state('');

  // Start-canary inline form for single-service Routes.
  let startingCanary = $state(false);
  let canaryService = $state('');
  let canaryPort = $state('');
  let canaryWeight = $state(10);
  let serviceNames: string[] = $state([]);

  $effect(() => {
    draftWeights = backends.map((b) => b.weight);
  });

  $effect(() => {
    if (!startingCanary || !ns) return;
    api
      .list('Service', ns)
      .then((r) => (serviceNames = r.objects.map((o) => o.metadata.name).sort()))
      .catch(() => {});
  });

  const draftTotal = $derived(draftWeights.reduce((sum, w) => sum + (Number.isFinite(w) ? Math.max(0, w) : 0), 0));
  const dirty = $derived(
    isWeighted &&
      draftWeights.length === backends.length &&
      draftWeights.some((w, i) => w !== backends[i].weight)
  );

  function pctFor(w: number): number {
    return draftTotal > 0 ? Math.round((Math.max(0, w) * 100) / draftTotal) : 0;
  }

  function applyPreset(first: number, second: number) {
    if (draftWeights.length < 2) return;
    draftWeights = [first, second, ...draftWeights.slice(2).map(() => 0)];
  }

  async function saveSpec(nextSpec: Record<string, unknown>, message: string) {
    busy = true;
    error = '';
    try {
      const manifest = {
        apiVersion: 'legion/v1',
        kind: 'Route',
        metadata: {
          name,
          namespace: ns,
          ...(route.metadata.labels && Object.keys(route.metadata.labels).length
            ? { labels: route.metadata.labels }
            : {})
        },
        spec: nextSpec
      };
      await api.apply({ yaml: toYaml(manifest), dryRun: false });
      toast(message);
    } catch (e) {
      error = (e as Error).message;
    } finally {
      busy = false;
    }
  }

  async function applyWeights() {
    if (draftTotal <= 0) {
      error = t('at least one backend must have weight above 0');
      return;
    }
    const nextBackends = backends.map((b, i) => ({
      service: b.service,
      port: b.port,
      weight: Math.max(0, Math.min(10000, Math.round(draftWeights[i] ?? 0)))
    }));
    await saveSpec(
      withRouteBackends(spec, nextBackends),
      t('Updated traffic weights for Route {name}.', { name })
    );
  }

  async function promote(target: { service: string; port?: number }, label: string) {
    const ok = await ask(
      t('{action}: send 100% of {host}{path} traffic to Service {service}?', {
        action: label,
        host: String(spec.host ?? ''),
        path: String(spec.path ?? '/'),
        service: target.service
      }),
      { action: label }
    );
    if (!ok) return;
    await saveSpec(
      promoteRouteBackend(spec, target.service, target.port),
      t('Route {name} now sends 100% of traffic to {service}.', { name, service: target.service })
    );
  }

  async function startCanary() {
    const svc = canaryService.trim();
    if (!svc) {
      error = t('choose a canary Service');
      return;
    }
    const stable = backends[0];
    if (!stable) return;
    let port: number | undefined;
    if (canaryPort.trim()) {
      const parsed = Number(canaryPort.trim());
      if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
        error = t('port must be between 1 and 65535');
        return;
      }
      port = parsed;
    }
    const cw = Math.max(0, Math.min(100, Math.round(canaryWeight)));
    const sw = Math.max(0, 100 - cw);
    await saveSpec(
      withRouteBackends(spec, [
        { service: stable.service, port: stable.port, weight: sw },
        { service: svc, port, weight: cw }
      ]),
      t('Started canary split on Route {name} ({stable} {sw}% / {canary} {cw}%).', {
        name,
        stable: stable.service,
        sw,
        canary: svc,
        cw
      })
    );
    startingCanary = false;
    canaryService = '';
    canaryPort = '';
  }

  const matches = $derived(
    Array.isArray(spec.matches) ? (spec.matches as Record<string, unknown>[]) : []
  );
  const headers = $derived(
    spec.headers && typeof spec.headers === 'object'
      ? (spec.headers as { responseSet?: Record<string, string>; responseRemove?: string[] })
      : null
  );
  const cors = $derived(
    spec.cors && typeof spec.cors === 'object'
      ? (spec.cors as {
          allowOrigins?: string[];
          allowMethods?: string[];
          allowHeaders?: string[];
          exposeHeaders?: string[];
          allowCredentials?: boolean;
          maxAgeSeconds?: number;
        })
      : null
  );
  const rateLimit = $derived(
    spec.rateLimit && typeof spec.rateLimit === 'object'
      ? (spec.rateLimit as { requestsPerSecond?: number; burst?: number; by?: string })
      : null
  );
</script>

<section class="card traffic-card" aria-label={t('Traffic controls')}>
  <header class="traffic-head">
    <div>
      <h2>{t('Traffic split & canary')}</h2>
      {#if isWeighted}
        <p class="muted small">
          {t('Adjust backend weights live, promote a canary to 100%, or abort back to the primary Service.')}
        </p>
      {:else if backends.length === 1}
        <p class="muted small">
          {t('All traffic currently goes to {service}. Start a canary split to shift traffic gradually to another Service.', {
            service: backends[0].service
          })}
        </p>
      {/if}
    </div>
    {#if !isWeighted && backends.length === 1}
      <button
        type="button"
        class="sm"
        disabled={!!why || busy}
        title={why ?? ''}
        onclick={() => {
          startingCanary = !startingCanary;
          error = '';
        }}
      >
        {startingCanary ? t('Cancel') : t('Start canary split')}
      </button>
    {/if}
  </header>

  {#if !isWeighted && startingCanary && backends.length === 1}
    <div class="canary-start">
      <div class="grid-3">
        <div class="field">
          <label for="rt-canary-svc">{t('Canary Service')}</label>
          <input
            id="rt-canary-svc"
            bind:value={canaryService}
            list="rt-svc-list"
            placeholder="web-v2"
            autocomplete="off"
          />
          <datalist id="rt-svc-list">
            {#each serviceNames.filter((s) => s !== backends[0].service) as s (s)}
              <option value={s}></option>
            {/each}
          </datalist>
        </div>
        <div class="field">
          <label for="rt-canary-port">{t('Canary port (optional)')}</label>
          <input id="rt-canary-port" type="number" min="1" max="65535" bind:value={canaryPort} placeholder={t('default')} />
        </div>
        <div class="field">
          <label for="rt-canary-weight">{t('Initial canary share ({pct}%)', { pct: canaryWeight })}</label>
          <input id="rt-canary-weight" type="range" min="0" max="100" step="5" bind:value={canaryWeight} />
        </div>
      </div>
      <div class="row">
        <button type="button" class="primary sm" disabled={busy || !!why} onclick={startCanary}>
          {t('Apply split ({a}% / {b}%)', { a: 100 - canaryWeight, b: canaryWeight })}
        </button>
      </div>
    </div>
  {/if}

  {#if isWeighted}
    <div class="weights-list">
      {#each backends as b, i (`${b.service}:${b.port ?? ''}`)}
        {@const w = draftWeights[i] ?? b.weight}
        {@const pct = pctFor(w)}
        <div class="weight-row">
          <div class="weight-meta">
            <a href="/k/Service/{encodeURIComponent(ns)}/{encodeURIComponent(b.service)}">
              <strong>{b.service}</strong>{#if b.port}<span class="muted">:{b.port}</span>{/if}
            </a>
            <span class="pct num">{pct}%</span>
          </div>
          <div class="weight-controls">
            <input
              type="range"
              min="0"
              max="100"
              step="1"
              value={Math.min(100, w)}
              disabled={busy || !!why}
              aria-label={t('Weight slider for {service}', { service: b.service })}
              oninput={(e) => {
                const next = [...draftWeights];
                next[i] = Number(e.currentTarget.value);
                draftWeights = next;
              }}
            />
            <input
              type="number"
              class="weight-num"
              min="0"
              max="10000"
              value={w}
              disabled={busy || !!why}
              aria-label={t('Weight for {service}', { service: b.service })}
              oninput={(e) => {
                const next = [...draftWeights];
                next[i] = Number(e.currentTarget.value);
                draftWeights = next;
              }}
            />
            <button
              type="button"
              class="sm"
              disabled={busy || !!why}
              title={why ?? t('Send 100% of traffic to {service}', { service: b.service })}
              onclick={() => promote(b, t('Promote {service}', { service: b.service }))}
            >
              {t('Promote')}
            </button>
          </div>
          <div class="bar-track" aria-hidden="true">
            <div class="bar-fill" style:width="{pct}%"></div>
          </div>
        </div>
      {/each}
    </div>

    <div class="row weight-actions">
      {#if backends.length === 2}
        <span class="muted small">{t('Presets:')}</span>
        <button type="button" class="sm" disabled={busy || !!why} onclick={() => applyPreset(90, 10)}>90 / 10</button>
        <button type="button" class="sm" disabled={busy || !!why} onclick={() => applyPreset(50, 50)}>50 / 50</button>
        <button type="button" class="sm" disabled={busy || !!why} onclick={() => applyPreset(10, 90)}>10 / 90</button>
      {/if}
      <button
        type="button"
        class="primary sm"
        disabled={busy || !!why || !dirty || draftTotal <= 0}
        title={why ?? ''}
        onclick={applyWeights}
      >
        {t('Apply weights')}
      </button>
      {#if backends.length >= 2}
        <button
          type="button"
          class="sm danger"
          disabled={busy || !!why}
          title={why ?? t('Abort canary and return 100% of traffic to {service}', { service: backends[0].service })}
          onclick={() => promote(backends[0], t('Abort canary'))}
        >
          {t('Abort canary')}
        </button>
      {/if}
    </div>
  {/if}

  {#if error}<p class="error" role="alert">{error}</p>{/if}

  {#if matches.length || spec.stripPrefix || spec.rewritePath || rateLimit || cors || headers}
    <div class="controls-grid">
      {#if matches.length}
        <div class="ctrl-box">
          <h3>{t('Canary match rules')}</h3>
          <ul class="plain mono small">
            {#each matches as m, idx (idx)}
              <li>
                {#each Object.entries((m.headers as Record<string, string>) ?? {}) as [k, v] (k)}
                  <span class="tag">header {k}={v}</span>
                {/each}
                {#each Object.entries((m.cookies as Record<string, string>) ?? {}) as [k, v] (k)}
                  <span class="tag">cookie {k}={v}</span>
                {/each}
                → <a href="/k/Service/{encodeURIComponent(ns)}/{encodeURIComponent(String(m.service ?? ''))}">{m.service}{#if m.port}:{m.port}{/if}</a>
              </li>
            {/each}
          </ul>
        </div>
      {/if}

      {#if spec.stripPrefix || spec.rewritePath}
        <div class="ctrl-box">
          <h3>{t('Path rewrite')}</h3>
          <p class="mono small">
            {#if spec.stripPrefix}
              {t('Strip matched prefix {path}', { path: String(spec.path ?? '/') })}
            {:else}
              {String(spec.path ?? '/')} → {String(spec.rewritePath)}
            {/if}
          </p>
        </div>
      {/if}

      {#if rateLimit}
        <div class="ctrl-box">
          <h3>{t('Rate limit')}</h3>
          <p class="mono small">
            {t('{rps} req/s (burst {burst}), per {by}', {
              rps: rateLimit.requestsPerSecond ?? 0,
              burst: rateLimit.burst ?? rateLimit.requestsPerSecond ?? 0,
              by: rateLimit.by === 'route' ? t('route') : t('client IP')
            })}
          </p>
        </div>
      {/if}

      {#if cors}
        <div class="ctrl-box">
          <h3>{t('CORS')}</h3>
          <p class="mono small">
            {t('Origins: {origins}', { origins: (cors.allowOrigins ?? []).join(', ') })}
            {#if cors.allowMethods?.length} · {cors.allowMethods.join(', ')}{/if}
            {#if cors.allowCredentials} · {t('credentials')}{/if}
            {#if cors.maxAgeSeconds !== undefined} · max-age {cors.maxAgeSeconds}s{/if}
          </p>
        </div>
      {/if}

      {#if headers}
        <div class="ctrl-box">
          <h3>{t('Response headers')}</h3>
          <ul class="plain mono small">
            {#each Object.entries(headers.responseSet ?? {}) as [k, v] (k)}
              <li>+ {k}: {v}</li>
            {/each}
            {#each headers.responseRemove ?? [] as k (k)}
              <li>− {k}</li>
            {/each}
          </ul>
        </div>
      {/if}
    </div>
  {/if}
</section>

<style>
  .traffic-card {
    margin: 0 0 1rem;
  }
  .traffic-head {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: 1rem;
    margin-bottom: 0.75rem;
  }
  .traffic-head h2 {
    margin: 0 0 0.2rem;
    font-size: 1rem;
  }
  .traffic-head p {
    margin: 0;
  }
  .canary-start {
    padding: 0.75rem;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--bg-soft, transparent);
    margin-bottom: 0.75rem;
  }
  .grid-3 {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 0.65rem;
    margin-bottom: 0.65rem;
  }
  @media (max-width: 720px) {
    .grid-3 {
      grid-template-columns: 1fr;
    }
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
  }
  .field label {
    font-size: 0.82rem;
    font-weight: 500;
  }
  .weights-list {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    margin-bottom: 0.85rem;
  }
  .weight-row {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }
  .weight-meta {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
  }
  .pct {
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  .weight-controls {
    display: flex;
    align-items: center;
    gap: 0.6rem;
  }
  .weight-controls input[type='range'] {
    flex: 1;
  }
  .weight-num {
    width: 5.5rem;
  }
  .bar-track {
    height: 6px;
    border-radius: 999px;
    background: var(--line);
    overflow: hidden;
  }
  .bar-fill {
    height: 100%;
    background: var(--accent);
    transition: width 0.15s ease;
  }
  .weight-actions {
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
  }
  .controls-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 0.75rem;
    margin-top: 0.9rem;
    padding-top: 0.85rem;
    border-top: 1px solid var(--line);
  }
  .ctrl-box h3 {
    margin: 0 0 0.35rem;
    font-size: 0.85rem;
    color: var(--muted);
  }
  .ctrl-box p,
  .ctrl-box ul {
    margin: 0;
  }
  .ctrl-box li {
    margin-bottom: 0.25rem;
  }
</style>
