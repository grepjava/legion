<script lang="ts">
  // Guided Route form: builds a Route manifest with live YAML preview,
  // server-side dry-run diff, and apply (supporting HTTP/1.1, h2c/gRPC,
  // retries, TLS Secret, and ACME HTTP-01 / DNS-01 solvers).
  import { api, type ApplyResult } from '#lib/api.ts';
  import Diff from '#lib/Diff.svelte';
  import Ico from '#lib/Ico.svelte';
  import { blankRoute, buildRouteObject, type RouteFormState } from '#lib/route.ts';
  import { cannotWrite, namespaces, session, writableNamespace } from '#lib/session.svelte.ts';
  import { t } from '#lib/i18n.svelte.ts';
  import { toast } from '#lib/toast.svelte.ts';
  import { toYaml } from '#lib/yaml.ts';
  import { RotateCcw, X } from '@lucide/svelte';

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
        {t('Expose a Service by host and path, with optional h2c/gRPC, retries, and TLS or ACME DNS-01.')}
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

      <div class="grid-2">
        <div class="field">
          <label for="rf-svc">{t('Backend Service')}</label>
          <input id="rf-svc" bind:value={form.service} list="rf-svc-list" placeholder="web" autocomplete="off" />
          <datalist id="rf-svc-list">
            {#each serviceNames as s (s)}<option value={s}></option>{/each}
          </datalist>
        </div>
        <div class="field">
          <label for="rf-port">{t('Port')}</label>
          <input id="rf-port" type="number" min="1" max="65535" bind:value={form.port} placeholder={t('default')} />
          <span class="hint">{t('Required only if the Service exposes more than one TCP port.')}</span>
        </div>
      </div>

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
              <datalist id="rf-secret-list">
                {#each secretNames as s (s)}<option value={s}></option>{/each}
              </datalist>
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
  .field label {
    font-size: 0.82rem;
    font-weight: 600;
    color: var(--muted);
  }
  .hint {
    font-size: 0.76rem;
    color: var(--muted);
  }
  .tls-box {
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
    padding: 0.75rem 0.85rem;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    background: var(--bg);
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
    max-height: 22rem;
  }
  .actions {
    gap: 0.5rem;
  }
  .small {
    font-size: 0.82rem;
  }
</style>
