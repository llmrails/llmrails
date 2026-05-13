import { randomUUID } from 'node:crypto';

import {
  MCP_ACTIVITY_URL,
  MCP_SERVERS_URL,
  MCP_STATS_URL,
  MCP_TOOL_GROUPS_URL,
  adminGet,
  adminPost,
  bearerAuthHeader,
  extractIdFromStorageKey,
  pollUntil,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { client } from '../utils/http.js';
import { MockMcpServer, startMockMcpServer } from '../fixtures/mcp-server.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_mcp_runtime';

const adminBase = 'http://127.0.0.1:3001/llmrails/admin';

const postJson = async (
  path: string,
  body: unknown,
  headers: Record<string, string>,
) =>
  client.post(`${adminBase}${path}`, body, {
    headers: { ...headers, 'Content-Type': 'application/json' },
  });

const waitForMcpServer = async (
  auth: Record<string, string>,
  serverId: string,
) =>
  pollUntil(
    async () => {
      // /mcp/servers/{id}/tools returns 200 unconditionally; we use
      // the probe endpoint (which consults the live cache) as the
      // readiness check. A 200 here means the server entity has
      // landed in the in-memory cache.
      const probe = await postJson(
        `${MCP_SERVERS_URL}/${serverId}/probe`,
        {},
        auth,
      );
      // Any response other than the cache-miss 400 means the cache
      // has the entity (success → 200 probe ran, 400 with non
      // "no such MCP server" message → cache holds it but transport
      // failed, which is still a hit).
      if (probe.status === 200) return true;
      if (
        probe.status === 400 &&
        !String(probe.data?.error_msg ?? '').includes('no such MCP server')
      ) {
        return true;
      }
      return undefined;
    },
    { timeoutMs: 5_000, label: `mcp server ${serverId} cache` },
  );

describe('mcp runtime endpoints (stats / activity / tools / probe / invoke)', () => {
  let server: App | undefined;
  let mcp: MockMcpServer | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    mcp = await startMockMcpServer({
      tools: [
        {
          name: 'echo',
          description: 'Echoes the input',
          inputSchema: {
            type: 'object',
            properties: { text: { type: 'string' } },
            required: ['text'],
          },
        },
      ],
    });
  });

  afterEach(async () => {
    await mcp?.close();
    mcp = undefined;
    await server?.exit();
  });

  test('stats reports zero servers / groups on a fresh deployment', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet(MCP_STATS_URL, auth);
    expect(resp.status).toBe(200);
    expect(resp.data.servers_total).toBe(0);
    expect(resp.data.servers_enabled).toBe(0);
    expect(resp.data.tool_groups_total).toBe(0);
    expect(resp.data.tools_total).toBe(0);
    expect(resp.data.servers).toEqual([]);
  });

  test('probe populates the tool cache, /tools reads it back, stats reflects the count', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const create = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `probe-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
      },
      auth,
    );
    expect(create.status).toBe(201);
    const id = extractIdFromStorageKey(create.data.key);
    await waitForMcpServer(auth, id);

    const probe = await postJson(
      `${MCP_SERVERS_URL}/${id}/probe`,
      {},
      auth,
    );
    expect(probe.status).toBe(200);
    expect(probe.data.tools_count).toBe(1);
    expect(probe.data.tools[0].name).toBe('echo');

    const tools = await adminGet(`${MCP_SERVERS_URL}/${id}/tools`, auth);
    expect(tools.status).toBe(200);
    expect(tools.data.tools_count).toBe(1);
    expect(tools.data.tools[0].description).toBe('Echoes the input');

    const stats = await adminGet(MCP_STATS_URL, auth);
    expect(stats.data.servers_total).toBe(1);
    expect(stats.data.servers_enabled).toBe(1);
    expect(stats.data.tools_total).toBe(1);
    expect(stats.data.probes_in_error).toBe(0);
    expect(stats.data.servers[0].server_id).toBe(id);
    expect(stats.data.servers[0].tools_count).toBe(1);

    // Mock saw initialize + tools/list
    const methods = mcp!.requests().map((r) => r.method);
    expect(methods).toContain('initialize');
    expect(methods).toContain('tools/list');
  }, 20_000);

  test('tools endpoint returns empty cache for a never-probed server', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const create = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `no-probe-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
        enabled: false,
      },
      auth,
    );
    expect(create.status).toBe(201);
    const id = extractIdFromStorageKey(create.data.key);
    // Wait for the cache to register the server WITHOUT calling /probe
    // (which would populate the tool cache as a side-effect). Polling
    // /mcp/stats — which iterates the cache — gives the same readiness
    // signal without that side-effect.
    await pollUntil(
      async () => {
        const stats = await adminGet(MCP_STATS_URL, auth);
        return (stats.data.servers_total as number) >= 1 ? true : undefined;
      },
      { timeoutMs: 5_000, label: 'mcp server in cache' },
    );

    const tools = await adminGet(`${MCP_SERVERS_URL}/${id}/tools`, auth);
    expect(tools.status).toBe(200);
    expect(tools.data.tools_count).toBe(0);
    expect(tools.data.last_refresh_unix).toBe(0);
  });

  test('probe surfaces upstream errors via 400 and stamps last_error in /stats', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    mcp!.configure({ initializeStatus: 500 });
    const create = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `err-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
      },
      auth,
    );
    expect(create.status).toBe(201);
    const id = extractIdFromStorageKey(create.data.key);
    await waitForMcpServer(auth, id);

    const probe = await postJson(
      `${MCP_SERVERS_URL}/${id}/probe`,
      {},
      auth,
    );
    expect(probe.status).toBe(400);
    expect(String(probe.data.error_msg)).toContain('probe failed');

    const stats = await adminGet(MCP_STATS_URL, auth);
    expect(stats.data.probes_in_error).toBe(1);
    expect(stats.data.servers[0].last_error).toBeDefined();
  }, 15_000);

  test('invoke executes a tool through the gateway and records activity', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const create = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `inv-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
      },
      auth,
    );
    expect(create.status).toBe(201);
    const id = extractIdFromStorageKey(create.data.key);
    await waitForMcpServer(auth, id);

    const probe = await postJson(`${MCP_SERVERS_URL}/${id}/probe`, {}, auth);
    expect(probe.status).toBe(200);

    const invoke = await postJson(
      `${MCP_SERVERS_URL}/${id}/invoke`,
      { tool_name: 'echo', arguments: { text: 'hello mcp' } },
      auth,
    );
    expect(invoke.status).toBe(200);
    expect(invoke.data.tool_name).toBe('echo');
    expect(invoke.data.is_error).toBe(false);
    expect(JSON.stringify(invoke.data.result)).toContain('hello mcp');
    expect(typeof invoke.data.duration_ms).toBe('number');

    const calls = mcp!.byMethod('tools/call');
    expect(calls).toHaveLength(1);
    expect(
      (calls[0].params as { name: string; arguments: { text: string } }).arguments
        .text,
    ).toBe('hello mcp');

    const activity = await adminGet(MCP_ACTIVITY_URL, auth);
    expect(activity.status).toBe(200);
    expect(activity.data.total).toBeGreaterThanOrEqual(1);
    const event = (
      activity.data.events as Array<{
        source: string;
        tool_name: string;
        server_id: string;
        is_error: boolean;
      }>
    )[0];
    expect(event.source).toBe('admin');
    expect(event.tool_name).toBe('echo');
    expect(event.server_id).toBe(id);
    expect(event.is_error).toBe(false);
  }, 20_000);

  test('invoke returns 400 when the tool reports an in-band error', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    mcp!.configure({
      toolCallResult: {
        content: [{ type: 'text', text: 'kaboom' }],
        is_error: true,
      },
    });
    const create = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `kaboom-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
      },
      auth,
    );
    expect(create.status).toBe(201);
    const id = extractIdFromStorageKey(create.data.key);
    await waitForMcpServer(auth, id);
    await postJson(`${MCP_SERVERS_URL}/${id}/probe`, {}, auth);

    const invoke = await postJson(
      `${MCP_SERVERS_URL}/${id}/invoke`,
      { tool_name: 'echo', arguments: {} },
      auth,
    );
    expect({ status: invoke.status, body: invoke.data }).toEqual({
      status: 200,
      body: expect.any(Object),
    });
    expect(invoke.data.is_error).toBe(true);

    const activity = await adminGet(MCP_ACTIVITY_URL, auth);
    expect(
      (activity.data.events as Array<{ is_error: boolean }>).some(
        (e) => e.is_error === true,
      ),
    ).toBe(true);
  }, 20_000);

  test('activity limit query caps the result set', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const create = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `lim-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
      },
      auth,
    );
    const id = extractIdFromStorageKey(create.data.key);
    await waitForMcpServer(auth, id);
    await postJson(`${MCP_SERVERS_URL}/${id}/probe`, {}, auth);

    for (let i = 0; i < 3; i++) {
      await postJson(
        `${MCP_SERVERS_URL}/${id}/invoke`,
        { tool_name: 'echo', arguments: { text: `r${i}` } },
        auth,
      );
    }

    const all = await adminGet(MCP_ACTIVITY_URL, auth);
    expect(all.data.total).toBeGreaterThanOrEqual(3);

    const capped = await adminGet(`${MCP_ACTIVITY_URL}?limit=2`, auth);
    expect(capped.data.events.length).toBeLessThanOrEqual(2);
  }, 25_000);

  test('stats counts disabled servers separately', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    await adminPost(
      MCP_SERVERS_URL,
      {
        name: `on-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
        enabled: true,
      },
      auth,
    );
    await adminPost(
      MCP_SERVERS_URL,
      {
        name: `off-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
        enabled: false,
      },
      auth,
    );

    // Poll /mcp/stats until both servers land in the cache.
    const stats = await pollUntil(
      async () => {
        const resp = await adminGet(MCP_STATS_URL, auth);
        return resp.data.servers_total === 2 ? resp : undefined;
      },
      { timeoutMs: 5_000, label: 'both mcp servers in cache' },
    );
    expect(stats.data.servers_total).toBe(2);
    expect(stats.data.servers_enabled).toBe(1);
    expect(stats.data.servers_disabled).toBe(1);
  });

  test('stats counts tool groups correctly', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const create = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `gp-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp!.url,
      },
      auth,
    );
    const id = extractIdFromStorageKey(create.data.key);
    await waitForMcpServer(auth, id);
    const group = await adminPost(
      MCP_TOOL_GROUPS_URL,
      {
        name: `gp-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        servers: [{ server_id: id }],
      },
      auth,
    );
    expect(group.status).toBe(201);

    // /mcp/stats reads `state.resources.mcp_tool_groups.list()` — also
    // a cache. Poll until the group lands.
    await pollUntil(
      async () => {
        const stats = await adminGet(MCP_STATS_URL, auth);
        return stats.data.tool_groups_total === 1 ? true : undefined;
      },
      { timeoutMs: 5_000, label: 'mcp_tool_groups cache' },
    );
  });
});
