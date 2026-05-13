import { randomUUID } from 'node:crypto';

import {
  MCP_SERVERS_URL,
  MCP_TOOL_GROUPS_URL,
  MODELS_URL,
  PROVIDERS_URL,
  ROUTES_URL,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
  waitConfigPropagation,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_mcp_route';

const ensureProviderAndModel = async (
  auth: Record<string, string>,
  modelName: string,
) => {
  const providerId = `mcp-route-prov-${randomUUID()}`;
  await adminPut(
    `${PROVIDERS_URL}/${providerId}`,
    {
      name: providerId,
      type: 'openai',
      config: { api_key: 'k' },
    },
    auth,
  );
  await adminPost(
    MODELS_URL,
    { name: modelName, provider_id: providerId, model: 'upstream' },
    auth,
  );
};

const ensureMcpGroup = async (auth: Record<string, string>) => {
  const sServer = await adminPost(
    MCP_SERVERS_URL,
    {
      name: `s-${randomUUID().replace(/[^a-z0-9]/gi, '')}`,
      transport: 'streamable_http',
      url: 'https://x.example.com/mcp',
    },
    auth,
  );
  expect(sServer.status).toBe(201);
  const serverId = extractIdFromStorageKey(sServer.data.key);
  await waitConfigPropagation();

  const groupName = `g-${randomUUID().replace(/[^a-z0-9]/gi, '')}`;
  const group = await adminPost(
    MCP_TOOL_GROUPS_URL,
    {
      name: groupName,
      servers: [{ server_id: serverId }],
    },
    auth,
  );
  expect(group.status).toBe(201);
  await waitConfigPropagation();
  return { serverId, groupName };
};

describe('routes × mcp tool groups', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('route accepts and round-trips a known mcp_tool_groups reference', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelName = `m-${randomUUID()}`;
    await ensureProviderAndModel(auth, modelName);
    const { groupName } = await ensureMcpGroup(auth);

    const create = await adminPost(
      ROUTES_URL,
      {
        name: `route-${randomUUID()}`,
        attempts: [{ model_name: modelName }],
        mcp_tool_groups: [groupName],
      },
      auth,
    );
    expect(create.status).toBe(201);

    const id = extractIdFromStorageKey(create.data.key);
    const got = await adminGet(`${ROUTES_URL}/${id}`, auth);
    expect(got.data.value.mcp_tool_groups).toEqual([groupName]);
  });

  test('route rejects an unknown mcp_tool_groups reference', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelName = `m-${randomUUID()}`;
    await ensureProviderAndModel(auth, modelName);

    const resp = await adminPost(
      ROUTES_URL,
      {
        name: `route-${randomUUID()}`,
        attempts: [{ model_name: modelName }],
        mcp_tool_groups: [`nope-${randomUUID()}`],
      },
      auth,
    );
    expect(resp.status).toBe(400);
    expect(String(resp.data.error_msg)).toContain('unknown MCP tool group');
  });

  test('schema rejects more than 16 mcp_tool_groups', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelName = `m-${randomUUID()}`;
    await ensureProviderAndModel(auth, modelName);

    const resp = await adminPost(
      ROUTES_URL,
      {
        name: `route-${randomUUID()}`,
        attempts: [{ model_name: modelName }],
        mcp_tool_groups: Array.from({ length: 17 }, (_, i) => `g${i}`),
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('schema rejects duplicate entries in mcp_tool_groups', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelName = `m-${randomUUID()}`;
    await ensureProviderAndModel(auth, modelName);
    const { groupName } = await ensureMcpGroup(auth);

    const resp = await adminPost(
      ROUTES_URL,
      {
        name: `route-${randomUUID()}`,
        attempts: [{ model_name: modelName }],
        mcp_tool_groups: [groupName, groupName],
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('omitted mcp_tool_groups is the default (route works without MCP)', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const modelName = `m-${randomUUID()}`;
    await ensureProviderAndModel(auth, modelName);

    const resp = await adminPost(
      ROUTES_URL,
      {
        name: `route-${randomUUID()}`,
        attempts: [{ model_name: modelName }],
      },
      auth,
    );
    expect(resp.status).toBe(201);
    expect(resp.data.value.mcp_tool_groups ?? []).toEqual([]);
  });
});
