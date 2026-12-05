// Guided Route builder: turns form answers into a Route manifest (`RouteSpec`,
// DESIGN.md §5.8) for live YAML preview, dry-run diff, and `api.apply`.
import { t } from '#lib/i18n.svelte.ts';

export type RouteProtocol = 'http1' | 'h2c';
export type RouteTlsMode = 'none' | 'secret' | 'acme-http01' | 'acme-dns01';
export type RouteDnsProvider = 'cloudflare' | 'rfc2136' | 'webhook';
export type RouteTsigAlgo = 'hmac-sha256' | 'hmac-sha384' | 'hmac-sha512';

export interface RouteFormState {
  name: string;
  namespace: string;
  host: string;
  path: string;
  service: string;
  port: string;
  protocol: RouteProtocol;
  /** Empty string = unset (default 1 safe retry); `'0'..'5'` explicit. */
  retries: string;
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

export function blankRoute(namespace: string): RouteFormState {
  return {
    name: '',
    namespace,
    host: '',
    path: '/',
    service: '',
    port: '',
    protocol: 'http1',
    retries: '',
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

/** Build the Route object described by the form, or a reason why it is not ready yet. */
export function buildRouteObject(f: RouteFormState): Record<string, unknown> | string {
  const name = f.name.trim();
  const namespace = f.namespace.trim();
  const host = f.host.trim().toLowerCase();
  const path = f.path.trim() || '/';
  const service = f.service.trim();

  if (!name) return t('give the Route a name');
  if (!namespace) return t('choose a namespace');
  if (!host) return t('give a host, such as shop.example.org');
  if (!path.startsWith('/')) return t('path must start with /');
  if (!service) return t('choose a backend Service');

  const spec: Record<string, unknown> = { host, path, service };

  const portText = f.port.trim();
  if (portText) {
    const port = Number(portText);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      return t('port must be between 1 and 65535');
    }
    spec.port = port;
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
