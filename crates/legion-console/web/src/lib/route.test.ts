import { describe, expect, it } from 'vitest';
import { blankRoute, buildRouteObject } from './route.ts';
import { toYaml } from './yaml.ts';

describe('Guided Route form', () => {
  it('builds a plain HTTP/1.1 Route and validates required fields', () => {
    const f = blankRoute('shop');
    expect(typeof buildRouteObject(f)).toBe('string');

    f.name = 'web';
    f.host = 'Shop.Example.org';
    f.service = 'frontend';
    const obj = buildRouteObject(f);
    expect(typeof obj).toBe('object');
    expect(obj).toEqual({
      apiVersion: 'legion/v1',
      kind: 'Route',
      metadata: { name: 'web', namespace: 'shop' },
      spec: {
        host: 'shop.example.org',
        path: '/',
        service: 'frontend'
      }
    });
  });

  it('builds an h2c gRPC Route with explicit port and retries', () => {
    const f = {
      ...blankRoute('api'),
      name: 'grpc',
      host: 'grpc.example.org',
      path: '/v1',
      service: 'orders',
      port: '50051',
      protocol: 'h2c' as const,
      retries: '2'
    };
    const obj = buildRouteObject(f);
    expect(typeof obj).toBe('object');
    const yaml = toYaml(obj as object);
    expect(yaml).toContain('protocol: h2c');
    expect(yaml).toContain('port: 50051');
    expect(yaml).toContain('retries: 2');
  });

  it('refuses wildcard host with ACME HTTP-01 and builds DNS-01 providers cleanly', () => {
    const base = {
      ...blankRoute('prod'),
      name: 'wild',
      host: '*.example.org',
      service: 'app',
      tlsMode: 'acme-http01' as const,
      tlsSecret: 'wild-cert'
    };
    expect(buildRouteObject(base)).toMatch(/wildcard/i);

    // Cloudflare DNS-01
    const cf = buildRouteObject({
      ...base,
      tlsMode: 'acme-dns01',
      acmeEmail: 'ops@example.org',
      dnsProvider: 'cloudflare',
      cfTokenSecret: 'cf-token',
      dnsTimeout: '90',
      dnsNameserver: '1.1.1.1:53'
    });
    expect(typeof cf).toBe('object');
    const cfYaml = toYaml(cf as object);
    expect(cfYaml).toContain('apiTokenSecret: cf-token');
    expect(cfYaml).toContain('propagationTimeoutSeconds: 90');
    expect(cfYaml).toContain('propagationNameserver: 1.1.1.1:53');

    // RFC 2136 DNS-01
    const rfc = buildRouteObject({
      ...base,
      tlsMode: 'acme-dns01',
      dnsProvider: 'rfc2136',
      rfcServer: 'ns1.example.org:53',
      rfcZone: 'example.org',
      rfcKeyName: 'legion-acme.',
      rfcAlgorithm: 'hmac-sha512',
      rfcSecret: 'tsig-key'
    });
    expect(typeof rfc).toBe('object');
    const rfcYaml = toYaml(rfc as object);
    expect(rfcYaml).toContain('tsigAlgorithm: hmac-sha512');
    expect(rfcYaml).toContain('tsigSecret: tsig-key');

    // Webhook DNS-01
    const wh = buildRouteObject({
      ...base,
      tlsMode: 'acme-dns01',
      dnsProvider: 'webhook',
      whEndpoint: 'https://dns.example.org/acme',
      whAuthSecret: 'wh-token'
    });
    expect(typeof wh).toBe('object');
    const whYaml = toYaml(wh as object);
    expect(whYaml).toContain('endpoint: https://dns.example.org/acme');
    expect(whYaml).toContain('authSecret: wh-token');
  });
});
