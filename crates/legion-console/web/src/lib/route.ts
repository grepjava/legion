// Guided Route builder & traffic helpers: turns form answers into a Route
// manifest (`RouteSpec`, DESIGN.md §5.8) for live YAML preview, dry-run diff,
// and `api.apply`, plus helpers for weighted backends and canary promotion.
import { t } from '#lib/i18n.svelte.ts';

export type RouteProtocol = 'http1' | 'h2c';
export type RouteTlsMode = 'none' | 'secret' | 'acme-http01' | 'acme-dns01';
export type RouteDnsProvider = 'cloudflare' | 'rfc2136' | 'webhook';
export type RouteTsigAlgo = 'hmac-sha256' | 'hmac-sha384' | 'hmac-sha512';
export type RouteBackendMode = 'single' | 'weighted';
export type RoutePathMode = 'none' | 'stripPrefix' | 'rewritePath';
export type RouteRateLimitBy = 'clientIp' | 'route';

export interface RouteBackendForm {
  service: string;
  port: string;
  weight: string;
}

export interface RouteMatchForm {
  kind: 'header' | 'cookie';
  name: string;
  value: string;
  service: string;
  port: string;
}

export interface RouteHeaderForm {
  name: string;
  value: string;
}

export interface RouteFormState {
  name: string;
  namespace: string;
  host: string;
  path: string;
  backendMode: RouteBackendMode;
  service: string;
  port: string;
  backends: RouteBackendForm[];
  matches: RouteMatchForm[];
  pathMode: RoutePathMode;
  rewritePath: string;
  protocol: RouteProtocol;
  /** Empty string = unset (default 1 safe retry); `'0'..'5'` explicit. */
  retries: string;
  rateLimitRps: string;
  rateLimitBurst: string;
  rateLimitBy: RouteRateLimitBy;
  responseHeaders: RouteHeaderForm[];
  responseRemove: string;
  corsOrigins: string;
  corsMethods: string;
  corsHeaders: string;
  corsExpose: string;
  corsCredentials: boolean;
  corsMaxAge: string;
  tlsMode: RouteTlsMode;
  tlsSecret: string;
  acmeEmail: string;
  acmeDirectory: string;
  dnsProvider: RouteDnsProvider;
  cfTokenSecret: string;
  cfZoneId: string;
  cfApiBase: string;
  rfcServer: string;
  rfcZone: string;
  rfcKeyName: string;
  rfcAlgorithm: RouteTsigAlgo;
  rfcSecret: string;
  whEndpoint: string;
  whAuthSecret: string;
  whAuthHeader: string;
  whAuthPrefix: string;
  dnsTimeout: string;
  dnsNameserver: string;
}

export interface ResolvedBackend {
  service: string;
  port?: number;
  weight: number;
  pct: number;
}

/** Normalized backend entries for any Route spec (single `service` or weighted `backends`). */
export function routeBackends(spec: Record<string, unknown> | undefined): ResolvedBackend[] {
  if (!spec) return [];
  const raw = Array.isArray(spec.backends) ? (spec.backends as Record<string, unknown>[]) : [];
  if (raw.length > 0) {
    const entries = raw
      .filter((b) => typeof b?.service === 'string' && b.service.length > 0)
      .map((b) => ({
        service: b.service as string,
        port: typeof b.port === 'number' ? b.port : undefined,
        weight: typeof b.weight === 'number' ? b.weight : 1
      }));
    const total = entries.reduce((sum, b) => sum + b.weight, 0);
    return entries.map((b) => ({
      ...b,
      pct: total > 0 ? Math.round((b.weight * 100) / total) : 0
    }));
  }
  if (typeof spec.service === 'string' && spec.service.length > 0) {
    return [
      {
        service: spec.service,
        port: typeof spec.port === 'number' ? spec.port : undefined,
        weight: 1,
        pct: 100
      }
    ];
  }
  return [];
}

/** Every distinct Service name referenced by a Route (`service`, `backends`, and `matches`). */
export function routeServices(spec: Record<string, unknown> | undefined): string[] {
  if (!spec) return [];
  const names = new Set<string>();
  for (const b of routeBackends(spec)) names.add(b.service);
  if (Array.isArray(spec.matches)) {
    for (const m of spec.matches as Record<string, unknown>[]) {
      if (typeof m?.service === 'string' && m.service.length > 0) names.add(m.service);
    }
  }
  return [...names];
}

/** Compact display summary of a Route's backends (e.g. `web-v1 90%, web-v2 10%`). */
export function formatRouteBackends(spec: Record<string, unknown> | undefined): string {
  const list = routeBackends(spec);
  if (list.length === 0) return '';
  if (list.length === 1 && !Array.isArray(spec?.backends)) {
    return list[0].service;
  }
  return list
    .map((b) => `${b.service}${b.port ? `:${b.port}` : ''} (${b.pct}%)`)
    .join(', ');
}

/** Returns a cloned Route spec with updated weighted backends (preserving all other fields). */
export function withRouteBackends(
  spec: Record<string, unknown>,
  backends: { service: string; port?: number; weight: number }[]
): Record<string, unknown> {
  const next: Record<string, unknown> = { ...spec };
  delete next.service;
  delete next.port;
  next.backends = backends.map((b) => ({
    service: b.service,
    ...(b.port !== undefined ? { port: b.port } : {}),
    weight: b.weight
  }));
  return next;
}

/** Collapses a weighted Route onto a single promoted backend Service (`service` + optional `port`). */
export function promoteRouteBackend(
  spec: Record<string, unknown>,
  service: string,
  port?: number
): Record<string, unknown> {
  const next: Record<string, unknown> = { ...spec };
  delete next.backends;
  next.service = service;
  if (port !== undefined) {
    next.port = port;
  } else {
    delete next.port;
  }
  return next;
}

export function blankRoute(namespace: string): RouteFormState {
  return {
    name: '',
    namespace,
    host: '',
    path: '/',
    backendMode: 'single',
    service: '',
    port: '',
    backends: [
      { service: '', port: '', weight: '90' },
      { service: '', port: '', weight: '10' }
    ],
    matches: [],
    pathMode: 'none',
    rewritePath: '',
    protocol: 'http1',
    retries: '',
    rateLimitRps: '',
    rateLimitBurst: '',
    rateLimitBy: 'clientIp',
    responseHeaders: [],
    responseRemove: '',
    corsOrigins: '',
    corsMethods: '',
    corsHeaders: '',
    corsExpose: '',
    corsCredentials: false,
    corsMaxAge: '',
    tlsMode: 'none',
    tlsSecret: '',
    acmeEmail: '',
    acmeDirectory: '',
    dnsProvider: 'cloudflare',
    cfTokenSecret: '',
    cfZoneId: '',
    cfApiBase: '',
    rfcServer: '',
    rfcZone: '',
    rfcKeyName: '',
    rfcAlgorithm: 'hmac-sha256',
    rfcSecret: '',
    whEndpoint: '',
    whAuthSecret: '',
    whAuthHeader: '',
    whAuthPrefix: '',
    dnsTimeout: '',
    dnsNameserver: ''
  };
}

function splitList(raw: string): string[] {
  return raw
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

/** Build the Route object described by the form, or a reason why it is not ready yet. */
export function buildRouteObject(f: RouteFormState): Record<string, unknown> | string {
  const name = f.name.trim();
  const namespace = f.namespace.trim();
  const host = f.host.trim().toLowerCase();
  const path = f.path.trim() || '/';

  if (!name) return t('give the Route a name');
  if (!namespace) return t('choose a namespace');
  if (!host) return t('give a host, such as shop.example.org');
  if (!path.startsWith('/')) return t('path must start with /');

  const spec: Record<string, unknown> = { host, path };

  if (f.backendMode === 'single') {
    const service = f.service.trim();
    if (!service) return t('choose a backend Service');
    spec.service = service;

    const portText = f.port.trim();
    if (portText) {
      const port = Number(portText);
      if (!Number.isInteger(port) || port < 1 || port > 65535) {
        return t('port must be between 1 and 65535');
      }
      spec.port = port;
    }
  } else {
    if (f.backends.length === 0) return t('add at least one weighted backend');
    const outBackends: Record<string, unknown>[] = [];
    let totalWeight = 0;
    for (const b of f.backends) {
      const svc = b.service.trim();
      if (!svc) return t('each weighted backend needs a Service');
      const wText = b.weight.trim();
      const weight = wText === '' ? 1 : Number(wText);
      if (!Number.isInteger(weight) || weight < 0 || weight > 10000) {
        return t('backend weights must be between 0 and 10000');
      }
      const entry: Record<string, unknown> = { service: svc, weight };
      const portText = b.port.trim();
      if (portText) {
        const port = Number(portText);
        if (!Number.isInteger(port) || port < 1 || port > 65535) {
          return t('port must be between 1 and 65535');
        }
        entry.port = port;
      }
      totalWeight += weight;
      outBackends.push(entry);
    }
    if (totalWeight <= 0) return t('at least one backend must have weight above 0');
    spec.backends = outBackends;
  }

  if (f.matches.length > 0) {
    const outMatches: Record<string, unknown>[] = [];
    for (const m of f.matches) {
      const key = m.name.trim();
      const val = m.value.trim();
      const svc = m.service.trim();
      if (!key || !val || !svc) {
        return t('each match rule needs a header/cookie name, value, and target Service');
      }
      const rule: Record<string, unknown> =
        m.kind === 'cookie' ? { cookies: { [key]: val }, service: svc } : { headers: { [key.toLowerCase()]: val }, service: svc };
      const portText = m.port.trim();
      if (portText) {
        const port = Number(portText);
        if (!Number.isInteger(port) || port < 1 || port > 65535) {
          return t('port must be between 1 and 65535');
        }
        rule.port = port;
      }
      outMatches.push(rule);
    }
    spec.matches = outMatches;
  }

  if (f.pathMode === 'stripPrefix') {
    spec.stripPrefix = true;
  } else if (f.pathMode === 'rewritePath') {
    const rw = f.rewritePath.trim();
    if (!rw || !rw.startsWith('/')) return t('rewrite path must start with /');
    spec.rewritePath = rw;
  }

  if (f.protocol === 'h2c') {
    spec.protocol = 'h2c';
  }

  const retriesText = f.retries.trim();
  if (retriesText !== '') {
    const retries = Number(retriesText);
    if (!Number.isInteger(retries) || retries < 0 || retries > 5) {
      return t('retries must be between 0 and 5');
    }
    spec.retries = retries;
  }

  const rpsText = f.rateLimitRps.trim();
  if (rpsText !== '') {
    const rps = Number(rpsText);
    if (!Number.isInteger(rps) || rps < 1 || rps > 1000000) {
      return t('rate limit requests/s must be between 1 and 1000000');
    }
    const rl: Record<string, unknown> = { requestsPerSecond: rps };
    const burstText = f.rateLimitBurst.trim();
    if (burstText !== '') {
      const burst = Number(burstText);
      if (!Number.isInteger(burst) || burst < 1 || burst > 1000000) {
        return t('rate limit burst must be between 1 and 1000000');
      }
      rl.burst = burst;
    }
    if (f.rateLimitBy === 'route') {
      rl.by = 'route';
    }
    spec.rateLimit = rl;
  }

  const responseSet: Record<string, string> = {};
  for (const h of f.responseHeaders) {
    const k = h.name.trim().toLowerCase();
    const v = h.value.trim();
    if (!k && !v) continue;
    if (!k) return t('each response header needs a name');
    responseSet[k] = v;
  }
  const responseRemove = splitList(f.responseRemove).map((h) => h.toLowerCase());
  if (Object.keys(responseSet).length > 0 || responseRemove.length > 0) {
    spec.headers = {
      ...(Object.keys(responseSet).length > 0 ? { responseSet } : {}),
      ...(responseRemove.length > 0 ? { responseRemove } : {})
    };
  }

  const origins = splitList(f.corsOrigins);
  if (origins.length > 0) {
    if (f.corsCredentials && origins.includes('*')) {
      return t('CORS credentials cannot be enabled with wildcard origin *');
    }
    const cors: Record<string, unknown> = { allowOrigins: origins };
    const methods = splitList(f.corsMethods).map((m) => m.toUpperCase());
    if (methods.length > 0) cors.allowMethods = methods;
    const allowH = splitList(f.corsHeaders);
    if (allowH.length > 0) cors.allowHeaders = allowH;
    const exposeH = splitList(f.corsExpose);
    if (exposeH.length > 0) cors.exposeHeaders = exposeH;
    if (f.corsCredentials) cors.allowCredentials = true;
    const maxAgeText = f.corsMaxAge.trim();
    if (maxAgeText !== '') {
      const age = Number(maxAgeText);
      if (!Number.isInteger(age) || age < 0 || age > 86400) {
        return t('CORS max age must be between 0 and 86400 seconds');
      }
      cors.maxAgeSeconds = age;
    }
    spec.cors = cors;
  }

  if (host.startsWith('*.') && f.tlsMode === 'acme-http01') {
    return t('wildcard hosts require ACME DNS-01 (or an existing TLS Secret)');
  }

  if (f.tlsMode !== 'none') {
    const tlsSecret = f.tlsSecret.trim();
    if (!tlsSecret) return t('give the TLS certificate Secret name');
    const tls: Record<string, unknown> = { secret: tlsSecret };

    if (f.tlsMode === 'acme-http01' || f.tlsMode === 'acme-dns01') {
      const acme: Record<string, unknown> = {};
      if (f.acmeDirectory.trim()) acme.directory = f.acmeDirectory.trim();
      if (f.acmeEmail.trim()) acme.email = f.acmeEmail.trim();

      if (f.tlsMode === 'acme-dns01') {
        const dns: Record<string, unknown> = {};
        if (f.dnsProvider === 'cloudflare') {
          const apiTokenSecret = f.cfTokenSecret.trim();
          if (!apiTokenSecret) return t('give the Cloudflare API token Secret name');
          const cf: Record<string, unknown> = { apiTokenSecret };
          if (f.cfZoneId.trim()) cf.zoneId = f.cfZoneId.trim();
          if (f.cfApiBase.trim()) cf.apiBase = f.cfApiBase.trim();
          dns.cloudflare = cf;
        } else if (f.dnsProvider === 'rfc2136') {
          const server = f.rfcServer.trim();
          const zone = f.rfcZone.trim();
          const tsigKeyName = f.rfcKeyName.trim();
          const tsigSecret = f.rfcSecret.trim();
          if (!server) return t('give the RFC 2136 DNS server');
          if (!zone) return t('give the DNS zone to update');
          if (!tsigKeyName) return t('give the TSIG key name');
          if (!tsigSecret) return t('give the TSIG Secret name');
          dns.rfc2136 = {
            server,
            zone,
            tsigKeyName,
            ...(f.rfcAlgorithm !== 'hmac-sha256' ? { tsigAlgorithm: f.rfcAlgorithm } : {}),
            tsigSecret
          };
        } else {
          const endpoint = f.whEndpoint.trim();
          if (!endpoint) return t('give the DNS webhook endpoint URL');
          const wh: Record<string, unknown> = { endpoint };
          if (f.whAuthSecret.trim()) wh.authSecret = f.whAuthSecret.trim();
          if (f.whAuthHeader.trim()) wh.authHeader = f.whAuthHeader.trim();
          if (f.whAuthPrefix.trim()) wh.authPrefix = f.whAuthPrefix.trim();
          dns.webhook = wh;
        }

        const timeoutText = f.dnsTimeout.trim();
        if (timeoutText !== '') {
          const timeout = Number(timeoutText);
          if (!Number.isInteger(timeout) || timeout < 0 || timeout > 300) {
            return t('propagation timeout must be between 0 and 300 seconds');
          }
          dns.propagationTimeoutSeconds = timeout;
        }
        if (f.dnsNameserver.trim()) {
          dns.propagationNameserver = f.dnsNameserver.trim();
        }
        acme.dns = dns;
      }

      tls.acme = acme;
    }

    spec.tls = tls;
  }

  return {
    apiVersion: 'legion/v1',
    kind: 'Route',
    metadata: { name, namespace },
    spec
  };
}
