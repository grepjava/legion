import { describe, expect, it } from 'vitest';
import {
  blankRoute,
  buildRouteObject,
  formatRouteBackends,
  promoteRouteBackend,
  routeBackends,
  routeServices,
  withRouteBackends
} from './route.ts';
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

  it('builds weighted/canary Routes with matches, path rewrites, rate limit, headers, and CORS', () => {
    const f = {
      ...blankRoute('shop'),
      name: 'canary',
      host: 'shop.example.org',
      path: '/api',
      backendMode: 'weighted' as const,
      backends: [
        { service: 'api-v1', port: '8080', weight: '90' },
        { service: 'api-v2', port: '', weight: '10' }
      ],
      matches: [
        { kind: 'header' as const, name: 'X-Canary', value: 'true', service: 'api-v2', port: '' },
        { kind: 'cookie' as const, name: 'beta', value: '1', service: 'api-v2', port: '8081' }
      ],
      pathMode: 'stripPrefix' as const,
      rateLimitRps: '50',
      rateLimitBurst: '100',
      rateLimitBy: 'clientIp' as const,
      responseHeaders: [{ name: 'X-Frame-Options', value: 'DENY' }],
      responseRemove: 'Server, X-Powered-By',
      corsOrigins: 'https://app.example.org',
      corsMethods: 'GET, POST',
      corsHeaders: 'Authorization, Content-Type',
      corsExpose: 'X-Request-Id',
      corsCredentials: true,
      corsMaxAge: '600'
    };
    const obj = buildRouteObject(f);
    expect(typeof obj).toBe('object');
    const yaml = toYaml(obj as object);
    expect(yaml).toContain('backends:');
    expect(yaml).toContain('service: api-v1');
    expect(yaml).toContain('weight: 90');
    expect(yaml).toContain('matches:');
    expect(yaml).toContain('x-canary: "true"');
    expect(yaml).toContain('stripPrefix: true');
    expect(yaml).toContain('requestsPerSecond: 50');
    expect(yaml).toContain('burst: 100');
    expect(yaml).toContain('x-frame-options: DENY');
    expect(yaml).toContain('allowCredentials: true');
    expect(yaml).toContain('maxAgeSeconds: 600');
  });

  it('rejects invalid weighted backends, wildcard CORS with credentials, and bad rewritePath', () => {
    const zeroWeight = {
      ...blankRoute('shop'),
      name: 'bad',
      host: 'shop.example.org',
      backendMode: 'weighted' as const,
      backends: [{ service: 'a', port: '', weight: '0' }]
    };
    expect(buildRouteObject(zeroWeight)).toMatch(/weight above 0/i);

    const badCors = {
      ...blankRoute('shop'),
      name: 'cors',
      host: 'shop.example.org',
      service: 'web',
      corsOrigins: '*',
      corsCredentials: true
    };
    expect(buildRouteObject(badCors)).toMatch(/credentials/i);

    const badRewrite = {
      ...blankRoute('shop'),
      name: 'rw',
      host: 'shop.example.org',
      service: 'web',
      pathMode: 'rewritePath' as const,
      rewritePath: 'v2'
    };
    expect(buildRouteObject(badRewrite)).toMatch(/start with/i);
  });

  it('computes backend weights, referenced services, weight updates, and canary promotion', () => {
    const route = {
      apiVersion: 'legion/v1',
      kind: 'Route',
      metadata: { name: 'shop', namespace: 'prod' },
      spec: {
        host: 'shop.example.org',
        path: '/',
        backends: [
          { service: 'web-v1', weight: 80 },
          { service: 'web-v2', port: 8080, weight: 20 }
        ],
        matches: [{ headers: { 'x-qa': '1' }, service: 'web-qa' }]
      }
    };

    expect(routeBackends(route.spec)).toEqual([
      { service: 'web-v1', port: undefined, weight: 80, pct: 80 },
      { service: 'web-v2', port: 8080, weight: 20, pct: 20 }
    ]);
    expect(routeServices(route.spec)).toEqual(['web-v1', 'web-v2', 'web-qa']);
    expect(formatRouteBackends(route.spec)).toBe('web-v1 (80%), web-v2:8080 (20%)');

    const shifted = withRouteBackends(route.spec, [
      { service: 'web-v1', weight: 50 },
      { service: 'web-v2', port: 8080, weight: 50 }
    ]);
    expect(shifted.service).toBeUndefined();
    expect(shifted.backends).toEqual([
      { service: 'web-v1', weight: 50 },
      { service: 'web-v2', port: 8080, weight: 50 }
    ]);

    const promoted = promoteRouteBackend(route.spec, 'web-v2', 8080);
    expect(promoted).toEqual({
      host: 'shop.example.org',
      path: '/',
      service: 'web-v2',
      port: 8080,
      matches: [{ headers: { 'x-qa': '1' }, service: 'web-qa' }]
    });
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
