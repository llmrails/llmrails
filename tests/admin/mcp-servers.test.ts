import { randomUUID } from 'node:crypto';

import {
  MCP_SERVERS_URL,
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_mcp_servers';

describe('admin mcp servers', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('full crud cycle', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const name = `mcp-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;

    const create = await adminPost(
      MCP_SERVERS_URL,
      {
        name,
        description: 'sample',
        transport: 'streamable_http',
        url: 'https://mcp.example.com/mcp',
        headers: { Authorization: 'Bearer xyz' },
        timeout_ms: 5_000,
        refresh_interval_secs: 30,
      },
      auth,
    );
    expect(create.status).toBe(201);
    expect(create.data.value.name).toBe(name);
    expect(create.data.value.transport).toBe('streamable_http');
    const id = extractIdFromStorageKey(create.data.key);

    const list = await adminGet(MCP_SERVERS_URL, auth);
    expect(list.data.total).toBe(1);

    const got = await adminGet(`${MCP_SERVERS_URL}/${id}`, auth);
    expect(got.status).toBe(200);
    expect(got.data.value.url).toBe('https://mcp.example.com/mcp');
    expect(got.data.value.timeout_ms).toBe(5_000);
    expect(got.data.value.headers.Authorization).toBe('Bearer xyz');

    const updated = await adminPut(
      `${MCP_SERVERS_URL}/${id}`,
      {
        name,
        transport: 'streamable_http',
        url: 'https://mcp.example.com/mcp/v2',
        enabled: false,
      },
      auth,
    );
    expect(updated.status).toBe(200);
    expect(updated.data.value.url).toBe('https://mcp.example.com/mcp/v2');
    expect(updated.data.value.enabled).toBe(false);

    const del = await adminDelete(`${MCP_SERVERS_URL}/${id}`, auth);
    expect(del.status).toBe(200);
    expect(del.data.deleted).toBe(1);

    const afterDelete = await adminGet(MCP_SERVERS_URL, auth);
    expect(afterDelete.data.total).toBe(0);
  });

  test('rejects duplicate server name', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const name = `dup-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;
    const body = {
      name,
      transport: 'streamable_http',
      url: 'https://x.example.com/mcp',
    };
    const first = await adminPost(MCP_SERVERS_URL, body, auth);
    expect(first.status).toBe(201);

    const dup = await adminPost(MCP_SERVERS_URL, body, auth);
    expect(dup.status).toBe(400);
    expect(String(dup.data.error_msg)).toContain('already exists');
  });

  test('accepts both supported transports', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    const http = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `h-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: 'https://h.example.com/mcp',
      },
      auth,
    );
    expect(http.status).toBe(201);

    const sse = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `s-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'sse',
        url: 'https://s.example.com/mcp',
      },
      auth,
    );
    expect(sse.status).toBe(201);
  });

  test('rejects unknown transport', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `bad-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'websocket',
        url: 'https://x.example.com/mcp',
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects non-http(s) url', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `bad-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: 'stdio://no',
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects name with illegal characters', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      MCP_SERVERS_URL,
      {
        name: 'has spaces',
        transport: 'streamable_http',
        url: 'https://x.example.com',
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('rejects out-of-range timeout / refresh interval', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    const tooLong = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `t-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: 'https://x.example.com',
        timeout_ms: 999_999,
      },
      auth,
    );
    expect(tooLong.status).toBe(400);

    const tooShort = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `s-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: 'https://x.example.com',
        refresh_interval_secs: 1,
      },
      auth,
    );
    expect(tooShort.status).toBe(400);
  });

  test('rejects missing required fields', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    const noTransport = await adminPost(
      MCP_SERVERS_URL,
      { name: `m-${randomUUID().replace(/[^a-z0-9]/gi, '')}`, url: 'https://x' },
      auth,
    );
    expect(noTransport.status).toBe(400);

    const noUrl = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `n-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
      },
      auth,
    );
    expect(noUrl.status).toBe(400);
  });

  test('rejects unknown additional property', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `e-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: 'https://x.example.com',
        custom: 'no',
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('get / delete returns 404 for unknown id', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const get = await adminGet(`${MCP_SERVERS_URL}/${randomUUID()}`, auth);
    expect(get.status).toBe(404);
    const del = await adminDelete(
      `${MCP_SERVERS_URL}/${randomUUID()}`,
      auth,
    );
    expect(del.status).toBe(404);
  });

  test('put with fixed id round-trips create then update', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const fixedId = `fixed-${randomUUID()}`;
    const body = {
      name: `fixed-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
      transport: 'streamable_http',
      url: 'https://fixed.example.com/mcp',
    };

    const first = await adminPut(
      `${MCP_SERVERS_URL}/${fixedId}`,
      body,
      auth,
    );
    expect(first.status).toBe(201);

    const second = await adminPut(
      `${MCP_SERVERS_URL}/${fixedId}`,
      { ...body, enabled: false },
      auth,
    );
    expect(second.status).toBe(200);
    expect(second.data.value.enabled).toBe(false);
  });
});
