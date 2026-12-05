<script lang="ts">
  // Guided Route form: builds a Route manifest with live YAML preview,
  // server-side dry-run diff, and apply (supporting single or weighted/canary
  // backends, header/cookie matches, path rewrites, rate limiting, response
  // headers, CORS, HTTP/1.1, h2c/gRPC, retries, TLS Secret, and ACME solvers).
  import { api, type ApplyResult } from '#lib/api.ts';
  import Diff from '#lib/Diff.svelte';
  import Ico from '#lib/Ico.svelte';
  import { blankRoute, buildRouteObject, type RouteFormState } from '#lib/route.ts';
  import { cannotWrite, namespaces, session, writableNamespace } from '#lib/session.svelte.ts';
  import { t } from '#lib/i18n.svelte.ts';
  import { toast } from '#lib/toast.svelte.ts';
  import { toYaml } from '#lib/yaml.ts';
  import { Plus, RotateCcw, Trash2, X } from '@lucide/svelte';

  let {
    onclose = () => {},
    oncreated = () => {}
  }: {
    onclose?: () => void;
    oncreated?: (namespace: string, name: string) => void;
  } = $props();

  let allNamespaces: string[] = $state([]);
  $effect(() => {
    if (session.me?.all) {
      api
        .list('Namespace')
        .then((r) => (allNamespaces = r.objects.map((o) => o.metadata.name).sort()))
        .catch(() => {});
    }
  });
  const nsChoices = $derived(namespaces(allNamespaces));

  const fresh = () => blankRoute(session.namespace || writableNamespace('') || nsChoices[0] || 'default');
  let form = $state<RouteFormState>(fresh());

  // Autocomplete suggestions for Services and Secrets in the chosen namespace.
  let serviceNames: string[] = $state([]);
  let secretNames: string[] = $state([]);
  $effect(() => {
    const ns = form.namespace.trim();
    serviceNames = [];
    secretNames = [];
    if (!ns) return;
    api
      .list('Service', ns)
      .then((r) => (serviceNames = r.objects.map((o) => o.metadata.name).sort()))
      .catch(() => {});
    api
      .list('Secret', ns)
      .then((r) => (secretNames = r.objects.map((o) => o.metadata.name).sort()))
      .catch(() => {});
  });

  const built = $derived(buildRouteObject(form));
  const yaml = $derived(typeof built === 'string' ? '' : toYaml(built));
  const why = $derived(cannotWrite(form.namespace, 'Route'));

  const weightTotal = $derived(
    form.backends.reduce((sum, b) => {
      const n = Number(b.weight);
      return sum + (Number.isInteger(n) && n > 0 ? n : 0);
    }, 0)
  );

  function switchBackendMode(mode: 'single' | 'weighted') {
    if (form.backendMode === mode) return;
    if (mode === 'weighted' && form.service.trim() && !form.backends[0]?.service.trim()) {
      form.backends[0] = { service: form.service.trim(), port: form.port, weight: '90' };
    }
    if (mode === 'single' && !form.service.trim() && form.backends[0]?.service.trim()) {
      form.service = form.backends[0].service.trim();
      form.port = form.backends[0].port;
    }
    form.backendMode = mode;
  }

  function addBackend() {
    form.backends.push({ service: '', port: '', weight: '10' });
  }
  function removeBackend(i: number) {
    form.backends.splice(i, 1);
  }
  function addMatch() {
    form.matches.push({ kind: 'header', name: 'x-canary', value: 'true', service: '', port: '' });
  }
  function removeMatch(i: number) {
    form.matches.splice(i, 1);
  }
  function addResponseHeader() {
    form.responseHeaders.push({ name: '', value: '' });
  }
  function removeResponseHeader(i: number) {
    form.responseHeaders.splice(i, 1);
  }

  let results: ApplyResult[] = $state([]);
  let dry = $state(false);
  let error = $state('');
  let busy = $state(false);

  // Clear stale dry-run output whenever the YAML changes.
  $effect(() => {
    void yaml;
    results = [];
    error = '';
  });

  function reset() {
    form = fresh();
    results = [];
    error = '';
  }

  async function run(dryRun: boolean) {
    busy = true;
    error = '';
    try {
      results = (await api.apply({ yaml, dryRun })).results;
      dry = dryRun;
      if (!dryRun) {
        const name = form.name.trim();
        const ns = form.namespace.trim();
        toast(t('Route {name} applied.', { name }));
        oncreated(ns, name);
      }
    } catch (e) {
      results = [];
      error = (e as Error).message;
    } finally {
      busy = false;
    }
  }
</script>

<section class="card route-builder" aria-label={t('Create a Route')}>
  <header class="builder-head">
    <div>
      <h2>{t('New Route')}</h2>
      <p class="muted small">
        {t('Expose one or more Services by host and path, with optional canary splits, rewrites, rate limits, and TLS.')}
      </p>
    </div>
    <div class="row">
      <button type="button" class="sm" onclick={reset} title={t('Reset the form')}>
        <Ico icon={RotateCcw} size={14} />{t('Reset')}
      </button>
      <button type="button" class="sm" onclick={onclose} aria-label={t('Close Route form')}>
        <Ico icon={X} size={14} />{t('Close')}
      </button>
    </div>
  </header>

  <div class="split">
    <form class="route-form" onsubmit={(e) => e.preventDefault()}>
      <datalist id="rf-svc-list">
        {#each serviceNames as s (s)}<option value={s}></option>{/each}
      </datalist>
      <datalist id="rf-secret-list">
        {#each secretNames as s (s)}<option value={s}></option>{/each}
      </datalist>

      <div class="grid-2">
        <div class="field">
          <label for="rf-name">{t('Name')}</label>
          <input id="rf-name" bind:value={form.name} placeholder="shop" autocomplete="off" />
        </div>
        <div class="field">
          <label for="rf-ns">{t('Namespace')}</label>
          {#if nsChoices.length}
            <select id="rf-ns" bind:value={form.namespace}>
              {#each nsChoices as ns (ns)}<option value={ns}>{ns}</option>{/each}
            </select>
          {:else}
            <input id="rf-ns" bind:value={form.namespace} placeholder="default" />
          {/if}
        </div>
      </div>

      <div class="grid-2">
        <div class="field">
          <label for="rf-host">{t('Host')}</label>
          <input id="rf-host" bind:value={form.host} placeholder="shop.example.org" autocomplete="off" />
          <span class="hint">{t('Wildcards like *.example.org require DNS-01 or an existing Secret.')}</span>
        </div>
        <div class="field">
          <label for="rf-path">{t('Path prefix')}</label>
          <input id="rf-path" bind:value={form.path} placeholder="/" autocomplete="off" />
        </div>
      </div>

      <div class="field">
        <span class="field-label">{t('Backends')}</span>
        <div class="row mode-row">
          <button
            type="button"
            class="sm"
            class:primary={form.backendMode === 'single'}
            onclick={() => switchBackendMode('single')}
          >
            {t('Single Service')}
          </button>
          <button
            type="button"
            class="sm"
            class:primary={form.backendMode === 'weighted'}
            onclick={() => switchBackendMode('weighted')}
          >
            {t('Weighted / Canary split')}
          </button>
        </div>
      </div>

      {#if form.backendMode === 'single'}
        <div class="grid-2">
          <div class="field">
            <label for="rf-svc">{t('Backend Service')}</label>
            <input id="rf-svc" bind:value={form.service} list="rf-svc-list" placeholder="web" autocomplete="off" />
          </div>
          <div class="field">
            <label for="rf-port">{t('Port')}</label>
            <input id="rf-port" type="number" min="1" max="65535" bind:value={form.port} placeholder={t('default')} />
            <span class="hint">{t('Required only if the Service exposes more than one TCP port.')}</span>
          </div>
        </div>
      {:else}
        <div class="tls-box">
          <div class="list-head">
            <span class="hint">{t('Traffic splits proportionally by weight across Services (0%–100%).')}</span>
            <button type="button" class="sm" onclick={addBackend}>
              <Ico icon={Plus} size={13} />{t('Add backend')}
            </button>
          </div>
          {#each form.backends as b, i (i)}
            {@const w = Number(b.weight)}
            {@const pct = weightTotal > 0 && Number.isInteger(w) && w >= 0 ? Math.round((w * 100) / weightTotal) : 0}
            <div class="backend-row">
              <input
                bind:value={b.service}
                list="rf-svc-list"
                placeholder={i === 0 ? 'web-v1' : 'web-v2'}
                aria-label={t('Backend Service')}
                autocomplete="off"
              />
              <input
                type="number"
                min="1"
                max="65535"
                bind:value={b.port}
                placeholder={t('port')}
                aria-label={t('Port')}
              />
              <input
                type="number"
                min="0"
                max="10000"
                bind:value={b.weight}
                placeholder="50"
                aria-label={t('Weight')}
              />
              <span class="mono small pct">{pct}%</span>
              <button
                type="button"
                class="sm"
                onclick={() => removeBackend(i)}
                disabled={form.backends.length <= 1}
                aria-label={t('Remove backend')}
              >
                <Ico icon={Trash2} size={13} />
              </button>
            </div>
          {/each}
        </div>
      {/if}

      <div class="grid-2">
        <div class="field">
          <label for="rf-proto">{t('Backend protocol')}</label>
          <select id="rf-proto" bind:value={form.protocol}>
            <option value="http1">{t('http1 (HTTP/1.1 & WebSocket)')}</option>
            <option value="h2c">{t('h2c (HTTP/2 cleartext & gRPC)')}</option>
          </select>
        </div>
        <div class="field">
          <label for="rf-retries">{t('Retries')}</label>
          <select id="rf-retries" bind:value={form.retries}>
            <option value="">{t('Default (1 safe GET/HEAD/OPTIONS retry)')}</option>
            <option value="0">{t('0 (disable retries)')}</option>
            <option value="1">{t('1 (include PUT/DELETE)')}</option>
            <option value="2">2</option>
            <option value="3">3</option>
            <option value="4">4</option>
            <option value="5">5</option>
          </select>
        </div>
      </div>

      <details class="controls-box">
        <summary>{t('Traffic controls (canary matches, rewrites, rate limit, headers, CORS)')}</summary>
        <div class="controls-body">
          <div class="grid-2">
            <div class="field">
              <label for="rf-path-mode">{t('Path rewrite')}</label>
              <select id="rf-path-mode" bind:value={form.pathMode}>
                <option value="none">{t('Keep original path')}</option>
                <option value="stripPrefix">{t('Strip route path prefix')}</option>
                <option value="rewritePath">{t('Replace prefix with custom path')}</option>
              </select>
            </div>
            {#if form.pathMode === 'rewritePath'}
              <div class="field">
                <label for="rf-rewrite">{t('Replacement prefix')}</label>
                <input id="rf-rewrite" bind:value={form.rewritePath} placeholder="/v2" autocomplete="off" />
              </div>
            {/if}
          </div>

          <div class="sub-group">
            <div class="list-head">
              <span class="field-label">{t('Header / cookie canary matches')}</span>
              <button type="button" class="sm" onclick={addMatch}>
                <Ico icon={Plus} size={13} />{t('Add match')}
              </button>
            </div>
            {#each form.matches as m, i (i)}
              <div class="match-row">
                <select bind:value={m.kind} aria-label={t('Match type')}>
                  <option value="header">{t('Header')}</option>
                  <option value="cookie">{t('Cookie')}</option>
                </select>
                <input bind:value={m.name} placeholder={m.kind === 'header' ? 'x-canary' : 'canary'} aria-label={t('Name')} />
                <input bind:value={m.value} placeholder="true" aria-label={t('Value')} />
                <input bind:value={m.service} list="rf-svc-list" placeholder="web-v2" aria-label={t('Target Service')} />
                <button type="button" class="sm" onclick={() => removeMatch(i)} aria-label={t('Remove match')}>
                  <Ico icon={Trash2} size={13} />
                </button>
              </div>
            {/each}
          </div>

          <div class="grid-3">
            <div class="field">
              <label for="rf-rl-rps">{t('Rate limit (req/s)')}</label>
              <input id="rf-rl-rps" type="number" min="1" bind:value={form.rateLimitRps} placeholder={t('off')} />
            </div>
            <div class="field">
              <label for="rf-rl-burst">{t('Burst')}</label>
              <input id="rf-rl-burst" type="number" min="1" bind:value={form.rateLimitBurst} placeholder={t('default')} />
            </div>
            <div class="field">
              <label for="rf-rl-by">{t('Rate limit scope')}</label>
              <select id="rf-rl-by" bind:value={form.rateLimitBy}>
                <option value="clientIp">{t('Per client IP')}</option>
                <option value="route">{t('Whole route')}</option>
              </select>
            </div>
          </div>

          <div class="sub-group">
            <div class="list-head">
              <span class="field-label">{t('Response headers')}</span>
              <button type="button" class="sm" onclick={addResponseHeader}>
                <Ico icon={Plus} size={13} />{t('Set header')}
              </button>
            </div>
            {#each form.responseHeaders as h, i (i)}
              <div class="hdr-row">
                <input bind:value={h.name} placeholder="X-Frame-Options" aria-label={t('Header name')} />
                <input bind:value={h.value} placeholder="DENY" aria-label={t('Header value')} />
                <button type="button" class="sm" onclick={() => removeResponseHeader(i)} aria-label={t('Remove header')}>
                  <Ico icon={Trash2} size={13} />
                </button>
              </div>
            {/each}
            <div class="field">
              <label for="rf-hdr-rm">{t('Remove response headers (comma-separated)')}</label>
              <input id="rf-hdr-rm" bind:value={form.responseRemove} placeholder="Server, X-Powered-By" autocomplete="off" />
            </div>
          </div>

          <div class="sub-group">
            <span class="field-label">{t('CORS')}</span>
            <div class="grid-2">
              <div class="field">
                <label for="rf-cors-orig">{t('Allowed origins (comma-separated)')}</label>
                <input id="rf-cors-orig" bind:value={form.corsOrigins} placeholder="https://app.example.org" autocomplete="off" />
              </div>
              <div class="field">
                <label for="rf-cors-meth">{t('Allowed methods')}</label>
                <input id="rf-cors-meth" bind:value={form.corsMethods} placeholder="GET, POST, PUT, DELETE" autocomplete="off" />
              </div>
            </div>
            {#if form.corsOrigins.trim()}
              <div class="grid-3">
                <div class="field">
                  <label for="rf-cors-hdr">{t('Allowed headers')}</label>
                  <input id="rf-cors-hdr" bind:value={form.corsHeaders} placeholder="Authorization, Content-Type" autocomplete="off" />
                </div>
                <div class="field">
                  <label for="rf-cors-exp">{t('Exposed headers')}</label>
                  <input id="rf-cors-exp" bind:value={form.corsExpose} placeholder="X-Request-Id" autocomplete="off" />
                </div>
                <div class="field">
                  <label for="rf-cors-age">{t('Max-Age (s)')}</label>
                  <input id="rf-cors-age" type="number" min="0" max="86400" bind:value={form.corsMaxAge} placeholder="600" />
                </div>
              </div>
              <label class="check-row">
                <input type="checkbox" bind:checked={form.corsCredentials} />
                <span>{t('Allow credentials (requires explicit origins, not *)')}</span>
              </label>
            {/if}
          </div>
        </div>
      </details>

      <div class="field">
        <label for="rf-tls">{t('TLS / HTTPS')}</label>
        <select id="rf-tls" bind:value={form.tlsMode}>
          <option value="none">{t('Plain HTTP (no TLS)')}</option>
          <option value="secret">{t('Existing certificate Secret')}</option>
          <option value="acme-http01">{t('ACME automatic certificate (HTTP-01 on port 80)')}</option>
          <option value="acme-dns01">{t('ACME automatic certificate (DNS-01 for wildcards / private)')}</option>
        </select>
      </div>

      {#if form.tlsMode !== 'none'}
        <div class="tls-box">
          <div class="grid-2">
            <div class="field">
              <label for="rf-secret">{t('Certificate Secret')}</label>
              <input
                id="rf-secret"
                bind:value={form.tlsSecret}
                list="rf-secret-list"
                placeholder="shop-cert"
                autocomplete="off"
              />
            </div>
            {#if form.tlsMode !== 'secret'}
              <div class="field">
                <label for="rf-email">{t('ACME email')}</label>
                <input id="rf-email" type="email" bind:value={form.acmeEmail} placeholder="ops@example.org" />
              </div>
            {/if}
          </div>

          {#if form.tlsMode !== 'secret'}
            <div class="field">
              <label for="rf-dir">{t('ACME directory URL')}</label>
              <input
                id="rf-dir"
                bind:value={form.acmeDirectory}
                placeholder={t("Let's Encrypt production (default)")}
                autocomplete="off"
              />
            </div>
          {/if}

          {#if form.tlsMode === 'acme-dns01'}
            <div class="field">
              <label for="rf-dns">{t('DNS-01 provider')}</label>
              <select id="rf-dns" bind:value={form.dnsProvider}>
                <option value="cloudflare">{t('Cloudflare API v4')}</option>
                <option value="rfc2136">{t('RFC 2136 Dynamic DNS (TSIG)')}</option>
                <option value="webhook">{t('HTTPS JSON Webhook')}</option>
              </select>
            </div>

            {#if form.dnsProvider === 'cloudflare'}
              <div class="grid-2">
                <div class="field">
                  <label for="rf-cf-secret">{t('API token Secret')}</label>
                  <input
                    id="rf-cf-secret"
                    bind:value={form.cfTokenSecret}
                    list="rf-secret-list"
                    placeholder="cf-dns-token"
                    autocomplete="off"
                  />
                </div>
                <div class="field">
                  <label for="rf-cf-zone">{t('Zone ID (optional)')}</label>
                  <input
                    id="rf-cf-zone"
                    bind:value={form.cfZoneId}
                    placeholder={t('auto-discovered')}
                    autocomplete="off"
                  />
                </div>
              </div>
            {:else if form.dnsProvider === 'rfc2136'}
              <div class="grid-2">
                <div class="field">
                  <label for="rf-rfc-server">{t('DNS server')}</label>
                  <input id="rf-rfc-server" bind:value={form.rfcServer} placeholder="ns1.example.org:53" />
                </div>
                <div class="field">
                  <label for="rf-rfc-zone">{t('Zone')}</label>
                  <input id="rf-rfc-zone" bind:value={form.rfcZone} placeholder="example.org" />
                </div>
              </div>
              <div class="grid-3">
                <div class="field">
                  <label for="rf-rfc-key">{t('TSIG key name')}</label>
                  <input id="rf-rfc-key" bind:value={form.rfcKeyName} placeholder="legion-acme." />
                </div>
                <div class="field">
                  <label for="rf-rfc-algo">{t('TSIG algorithm')}</label>
                  <select id="rf-rfc-algo" bind:value={form.rfcAlgorithm}>
                    <option value="hmac-sha256">hmac-sha256</option>
                    <option value="hmac-sha384">hmac-sha384</option>
                    <option value="hmac-sha512">hmac-sha512</option>
                  </select>
                </div>
                <div class="field">
                  <label for="rf-rfc-secret">{t('TSIG Secret')}</label>
                  <input id="rf-rfc-secret" bind:value={form.rfcSecret} list="rf-secret-list" placeholder="tsig-key" />
                </div>
              </div>
            {:else}
              <div class="field">
                <label for="rf-wh-url">{t('Webhook endpoint URL')}</label>
                <input id="rf-wh-url" bind:value={form.whEndpoint} placeholder="https://dns.example.org/acme" />
              </div>
              <div class="grid-3">
                <div class="field">
                  <label for="rf-wh-secret">{t('Auth Secret (optional)')}</label>
                  <input id="rf-wh-secret" bind:value={form.whAuthSecret} list="rf-secret-list" />
                </div>
                <div class="field">
                  <label for="rf-wh-hdr">{t('Auth header')}</label>
                  <input id="rf-wh-hdr" bind:value={form.whAuthHeader} placeholder="Authorization" />
                </div>
                <div class="field">
                  <label for="rf-wh-pfx">{t('Auth prefix')}</label>
                  <input id="rf-wh-pfx" bind:value={form.whAuthPrefix} placeholder="Bearer " />
                </div>
              </div>
            {/if}

            <div class="grid-2">
              <div class="field">
                <label for="rf-timeout">{t('Propagation timeout (s)')}</label>
                <input
                  id="rf-timeout"
                  type="number"
                  min="0"
                  max="300"
                  bind:value={form.dnsTimeout}
                  placeholder="60"
                />
              </div>
              <div class="field">
                <label for="rf-ns-check">{t('Propagation nameserver (optional)')}</label>
                <input id="rf-ns-check" bind:value={form.dnsNameserver} placeholder="1.1.1.1:53" />
              </div>
            </div>
          {/if}
        </div>
      {/if}
    </form>

    <div class="preview">
      <h3>{t('What will be applied')}</h3>
      {#if typeof built === 'string'}
        <p class="muted">{built}.</p>
      {:else}
        <pre class="yaml">{yaml}</pre>
      {/if}

      <div class="row actions">
        <button
          type="button"
          onclick={() => run(true)}
          disabled={busy || !yaml || !!why}
          title={why ?? ''}
        >
          {t('Show changes')}
        </button>
        <button
          type="button"
          class="primary"
          onclick={() => run(false)}
          disabled={busy || !yaml || !!why}
          aria-busy={busy}
          title={why ?? ''}
        >
          {t('Create Route')}
        </button>
      </div>
      {#if why}<p class="muted small">{t('Read only: {why}.', { why })}</p>{/if}
      {#if error}<p class="error" role="alert">{error}</p>{/if}
      {#if results.length}
        {#each results as r (r.key)}
          <p class="small">
            <strong>{r.key}</strong>: {dry ? t('would be {result}', { result: r.result }) : r.result}
          </p>
          {#if r.diff}<Diff text={r.diff} />{/if}
        {/each}
      {/if}
    </div>
  </div>
</section>

<style>
  .route-builder {
    margin: 0 0 1rem;
  }
  .builder-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 1rem;
    margin-bottom: 0.9rem;
  }
  .builder-head h2 {
    margin: 0 0 0.2rem;
    font-size: 1.05rem;
  }
  .builder-head p {
    margin: 0;
  }
  .split {
    display: grid;
    grid-template-columns: minmax(0, 1.35fr) minmax(0, 1fr);
    gap: 1.25rem;
    align-items: start;
  }
  @media (max-width: 960px) {
    .split {
      grid-template-columns: 1fr;
    }
  }
  .route-form {
    display: flex;
    flex-direction: column;
    gap: 0.7rem;
  }
  .grid-2 {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 0.7rem;
  }
  .grid-3 {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 0.7rem;
  }
  @media (max-width: 640px) {
    .grid-2,
    .grid-3 {
      grid-template-columns: 1fr;
    }
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 0.22rem;
  }
  .field label,
  .field-label {
    font-size: 0.82rem;
    font-weight: 600;
    color: var(--muted);
  }
  .hint {
    font-size: 0.76rem;
    color: var(--muted);
  }
  .mode-row {
    gap: 0.45rem;
  }
  .tls-box,
  .controls-box {
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    background: var(--bg);
  }
  .tls-box {
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
    padding: 0.75rem 0.85rem;
  }
  .controls-box summary {
    cursor: pointer;
    padding: 0.6rem 0.85rem;
    font-size: 0.84rem;
    font-weight: 600;
    color: var(--muted);
  }
  .controls-body {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    padding: 0 0.85rem 0.8rem;
  }
  .sub-group {
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
  }
  .list-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
  }
  .backend-row {
    display: grid;
    grid-template-columns: minmax(0, 1.5fr) 5.5rem 5.5rem 3rem auto;
    gap: 0.45rem;
    align-items: center;
  }
  .match-row {
    display: grid;
    grid-template-columns: 6rem minmax(0, 1fr) minmax(0, 1fr) minmax(0, 1fr) auto;
    gap: 0.45rem;
    align-items: center;
  }
  .hdr-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1.2fr) auto;
    gap: 0.45rem;
    align-items: center;
  }
  .pct {
    text-align: right;
    color: var(--muted);
  }
  .check-row {
    display: flex;
    align-items: center;
    gap: 0.45rem;
    font-size: 0.82rem;
    color: var(--muted);
  }
  .preview h3 {
    margin: 0 0 0.5rem;
    font-size: 0.92rem;
  }
  .yaml {
    margin: 0 0 0.75rem;
    padding: 0.75rem;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    background: var(--bg);
    font-size: 0.82rem;
    overflow: auto;
    max-height: 28rem;
  }
  .actions {
    gap: 0.5rem;
  }
  .small {
    font-size: 0.82rem;
  }
</style>
