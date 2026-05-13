// End-to-end MCP tool injection through the proxy.
//
// Verifies that when a Route is attached to an MCP tool group, real
// chat-completions / messages / responses requests reach the upstream
// with the MCP-published tools merged into the request's `tools` field.
//
// This catches the bug class that the worktree's source fixes
// addressed: cache-key shape mismatch made every MCP lookup silently
// miss, so the upstream saw an empty tools list even when the route
// had MCP attached. The admin-side tests check the API surface; these
// tests check what actually goes over the wire.

import { randomUUID } from 'node:crypto';

import {
  MCP_SERVERS_URL,
  MCP_TOOL_GROUPS_URL,
  MODELS_URL,
  PROVIDERS_URL,
  ROUTES_URL,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  pollUntil,
  startIsolatedAdminApp,
  waitConfigPropagation,
} from '../utils/admin.js';
import { MockMcpServer, startMockMcpServer } from '../fixtures/mcp-server.js';
import {
  OpenAiMockUpstream,
  buildOpenAiProviderConfig,
  startOpenAiMockUpstream,
} from '../utils/mock-upstream.js';
import { proxyPost } from '../utils/proxy.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_mcp_injection';
const API_KEY = 'sk-mcp-inj-real-client-key';
const UPSTREAM_API_KEY = 'upstream-mcp-inj';
const UPSTREAM_MODEL = 'mock-model';

const ensureCacheHas = async (
  serverId: string,
  auth: Record<string, string>,
) => {
  await pollUntil(
    async () => {
      const probe = await adminPost(
        MCP_TOOL_GROUPS_URL,
        {
          name: `__probe_${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
          servers: [{ server_id: serverId }],
        },
        auth,
      );
      if (probe.status === 201) {
        // Don't bother cleaning — the test's etcd prefix is throwaway.
        return true;
      }
      return undefined;
    },
    { timeoutMs: 5_000, label: `mcp cache contains ${serverId}` },
  );
};

describe('proxy MCP tool injection (end-to-end)', () => {
  let server: App | undefined;
  let upstream: OpenAiMockUpstream | undefined;
  let mcp: MockMcpServer | undefined;
  let modelName = '';
  let routeName = '';

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
    upstream = await startOpenAiMockUpstream();
    mcp = await startMockMcpServer({
      tools: [
        {
          name: 'get_weather',
          description: 'Look up the weather for a city.',
          inputSchema: {
            type: 'object',
            properties: { city: { type: 'string' } },
            required: ['city'],
          },
        },
        {
          name: 'echo',
          description: 'Echo a message back.',
          inputSchema: {
            type: 'object',
            properties: { text: { type: 'string' } },
            required: ['text'],
          },
        },
      ],
    });
    const auth = bearerAuthHeader(ADMIN_KEY);

    // Provider + Model pointed at the OpenAI mock upstream.
    const providerId = `provider-${randomUUID()}`;
    await adminPut(
      `${PROVIDERS_URL}/${providerId}`,
      {
        name: providerId,
        type: 'openai',
        config: buildOpenAiProviderConfig(upstream.apiBase, UPSTREAM_API_KEY),
      },
      auth,
    );
    modelName = `mock-model-${randomUUID()}`;
    await adminPost(
      MODELS_URL,
      {
        name: modelName,
        model: UPSTREAM_MODEL,
        provider_id: providerId,
      },
      auth,
    );

    // MCP server + tool group + route that attaches the group.
    const mcpServerResp = await adminPost(
      MCP_SERVERS_URL,
      {
        name: `mcp-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
        transport: 'streamable_http',
        url: mcp.url,
      },
      auth,
    );
    expect(mcpServerResp.status).toBe(201);
    const mcpServerId = extractIdFromStorageKey(mcpServerResp.data.key);
    await ensureCacheHas(mcpServerId, auth);
    // Trigger an immediate probe so the manager populates the tool
    // cache before we send chat requests — the periodic refresh would
    // pick it up eventually, but tests can't wait that long.
    const probeResp = await adminPost(
      `${MCP_SERVERS_URL}/${mcpServerId}/probe`,
      {},
      auth,
    );
    expect(probeResp.status).toBe(200);
    expect(probeResp.data.tools_count).toBe(2);

    const groupName = `grp-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;
    const groupResp = await adminPost(
      MCP_TOOL_GROUPS_URL,
      {
        name: groupName,
        servers: [{ server_id: mcpServerId }],
      },
      auth,
    );
    expect(groupResp.status).toBe(201);

    routeName = `route-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;
    const routeResp = await adminPost(
      ROUTES_URL,
      {
        name: routeName,
        attempts: [{ model_name: modelName }],
        mcp_tool_groups: [groupName],
      },
      auth,
    );
    expect(routeResp.status).toBe(201);

    // Per-key allowlist must include the Route name (clients call the
    // route by name).
    await adminPost(
      '/apikeys',
      {
        key: API_KEY,
        allowed_models: [routeName, modelName],
      },
      auth,
    );

    await waitConfigPropagation();
  });

  afterEach(async () => {
    await mcp?.close();
    await upstream?.close();
    await server?.exit();
  });

  test('chat-completions request gets MCP tools merged into request.tools', async () => {
    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [{ role: 'user', content: 'hi' }],
      },
      API_KEY,
    );
    expect(resp.status).toBe(200);

    const recorded = upstream!.recordedRequests();
    expect(recorded.length).toBe(1);
    const body = recorded[0].bodyJson as { tools?: unknown[] };
    expect(Array.isArray(body.tools)).toBe(true);
    expect(body.tools).toHaveLength(2);
    const names = (body.tools as Array<{ function: { name: string } }>).map(
      (t) => t.function.name,
    );
    expect(names.sort()).toEqual(['echo', 'get_weather']);
  });

  test('client-supplied tools merge alongside MCP tools (no name collision)', async () => {
    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [{ role: 'user', content: 'hi' }],
        tools: [
          {
            type: 'function',
            function: {
              name: 'caller_tool',
              description: 'A tool the caller provided.',
            },
          },
        ],
      },
      API_KEY,
    );
    expect(resp.status).toBe(200);

    const body = upstream!.recordedRequests()[0].bodyJson as {
      tools: Array<{ function: { name: string } }>;
    };
    const names = body.tools.map((t) => t.function.name).sort();
    // Three tools total: 1 caller-supplied + 2 from MCP.
    expect(names).toEqual(['caller_tool', 'echo', 'get_weather']);
  });

  test('client tool with same name as MCP tool wins (caller precedence)', async () => {
    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [{ role: 'user', content: 'hi' }],
        tools: [
          {
            type: 'function',
            function: {
              name: 'echo',
              description: 'Caller version of echo — should win over MCP.',
              parameters: { type: 'object', properties: {} },
            },
          },
        ],
      },
      API_KEY,
    );
    expect(resp.status).toBe(200);

    const body = upstream!.recordedRequests()[0].bodyJson as {
      tools: Array<{ function: { name: string; description?: string } }>;
    };
    // Still 2 entries (caller's echo + MCP's get_weather); caller's echo wins.
    const echo = body.tools.find((t) => t.function.name === 'echo');
    expect(echo?.function.description).toBe(
      'Caller version of echo — should win over MCP.',
    );
    const names = body.tools.map((t) => t.function.name).sort();
    expect(names).toEqual(['echo', 'get_weather']);
  });

  test('route without mcp_tool_groups does not inject anything', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const plainRoute = `plain-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;
    const created = await adminPost(
      ROUTES_URL,
      {
        name: plainRoute,
        attempts: [{ model_name: modelName }],
      },
      auth,
    );
    expect(created.status).toBe(201);

    // Make a fresh API key that allows the plain route. Updating the
    // existing key requires its resource id (not the key value); a
    // separate key is simpler.
    const plainApiKey = `sk-plain-${randomUUID()}`;
    const keyResp = await adminPost(
      '/apikeys',
      { key: plainApiKey, allowed_models: [plainRoute] },
      auth,
    );
    expect(keyResp.status).toBe(201);

    await waitConfigPropagation();
    upstream!.takeRecordedRequests();

    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: plainRoute,
        messages: [{ role: 'user', content: 'hi' }],
      },
      plainApiKey,
    );
    expect(resp.status).toBe(200);

    const body = upstream!.recordedRequests()[0].bodyJson as {
      tools?: unknown[];
    };
    expect(body.tools).toBeUndefined();
  });

  test('disabled MCP server is excluded from tool injection', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const { client } = await import('../utils/http.js');
    const list = await client.get(
      'http://127.0.0.1:3001/llmrails/admin/mcp/servers',
      { headers: auth },
    );
    const row = list.data.list[0];
    const serverId = row.key.split('/').pop();
    const disabled = await adminPut(
      `${MCP_SERVERS_URL}/${serverId}`,
      { ...row.value, enabled: false },
      auth,
    );
    expect(disabled.status).toBe(200);

    await waitConfigPropagation();
    upstream!.takeRecordedRequests();

    const resp = await proxyPost(
      '/v1/chat/completions',
      {
        model: routeName,
        messages: [{ role: 'user', content: 'hi' }],
      },
      API_KEY,
    );
    expect(resp.status).toBe(200);

    const body = upstream!.recordedRequests()[0].bodyJson as {
      tools?: unknown[];
    };
    // Either the field is absent OR the array is empty — both mean
    // "no tools injected".
    expect(body.tools === undefined || (body.tools as unknown[]).length === 0).toBe(
      true,
    );
  });
});
