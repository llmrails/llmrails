import { randomUUID } from 'node:crypto';

import { client } from './http.js';
import { App, defaultConfig } from './setup.js';

export const ADMIN_BASE_URL = 'http://127.0.0.1:3001';
export const ADMIN_PREFIX = '/llmrails/admin';
export const SCIM_PREFIX = '/scim/v2';
export const MODELS_URL = '/models';
export const PROVIDERS_URL = '/providers';
export const ROUTES_URL = '/routes';
export const BUDGETS_URL = '/budgets';
export const WEBHOOKS_URL = '/webhooks';
export const PROMPTS_URL = '/prompts';
export const PRICING_URL = '/pricing';
export const USERS_URL = '/users';
export const TEAMS_URL = '/teams';
export const CUSTOMERS_URL = '/customers';
export const BUSINESS_UNITS_URL = '/business_units';
export const ACCESS_PROFILES_URL = '/access_profiles';
export const MCP_SERVERS_URL = '/mcp/servers';
export const MCP_TOOL_GROUPS_URL = '/mcp/tool-groups';
export const MCP_STATS_URL = '/mcp/stats';
export const MCP_ACTIVITY_URL = '/mcp/activity';

export const adminUrl = (path: string) =>
  `${ADMIN_BASE_URL}${ADMIN_PREFIX}${path}`;

export const scimUrl = (path: string) =>
  `${ADMIN_BASE_URL}${SCIM_PREFIX}${path}`;

export const bearerAuthHeader = (key: string) => ({
  Authorization: `Bearer ${key}`,
});

export const xApiKeyHeader = (key: string) => ({
  'x-api-key': key,
});

export const extractIdFromStorageKey = (storageKey: string) => {
  const id = storageKey.split('/').pop();
  if (!id) throw new Error(`invalid storage key: ${storageKey}`);
  return id;
};

interface IsolatedAppOptions {
  adminKeys?: Array<{ key: string; access_profile?: string }>;
  clusterEnabled?: boolean;
  /** Extra environment variables passed to the gateway process. */
  env?: Record<string, string>;
}

export const startIsolatedAdminApp = async (
  adminKey: string,
  opts: IsolatedAppOptions = {},
) => {
  const keys = opts.adminKeys ?? [{ key: adminKey }];
  return (await (
    await App.spawn(
      defaultConfig({
        deployment: {
          etcd: {
            prefix: `/ai-admin-${randomUUID()}`,
          },
          admin: { admin_key: keys },
          ...(opts.clusterEnabled === undefined
            ? {}
            : { cluster: { enabled: opts.clusterEnabled } }),
        },
        server: {
          proxy: { listen: '127.0.0.1:3000' },
          admin: { listen: '127.0.0.1:3001' },
        },
      }),
      0,
      opts.env,
    )
  )
    .waitForReady(3000)
    .then((app) => app.waitForReady(3001))) as App;
};

export const adminGet = async (
  path: string,
  headers: Record<string, string> = {},
) => client.get(adminUrl(path), { headers });

export const adminPost = async (
  path: string,
  body: unknown,
  headers: Record<string, string> = {},
) => client.post(adminUrl(path), body, { headers });

export const adminPut = async (
  path: string,
  body: unknown,
  headers: Record<string, string> = {},
) => client.put(adminUrl(path), body, { headers });

export const adminDelete = async (
  path: string,
  headers: Record<string, string> = {},
) => client.delete(adminUrl(path), { headers });

export const scimGet = async (
  path: string,
  headers: Record<string, string> = {},
) => client.get(scimUrl(path), { headers });

export const scimPost = async (
  path: string,
  body: unknown,
  headers: Record<string, string> = {},
) => client.post(scimUrl(path), body, { headers });

export const scimDelete = async (
  path: string,
  headers: Record<string, string> = {},
) => client.delete(scimUrl(path), { headers });

/** Wait long enough for an etcd watch/propagation cycle to land
 *  the just-written entity into the in-process resource cache. */
export const waitConfigPropagation = async (ms = 1000) =>
  new Promise((resolve) => setTimeout(resolve, ms));

/** Poll `check` every `intervalMs` until it resolves truthy (or rejects). */
export const pollUntil = async <T>(
  check: () => Promise<T | undefined>,
  {
    timeoutMs = 5_000,
    intervalMs = 100,
    label = 'condition',
  }: { timeoutMs?: number; intervalMs?: number; label?: string } = {},
): Promise<T> => {
  const deadline = Date.now() + timeoutMs;
  let lastErr: unknown;
  while (Date.now() < deadline) {
    try {
      const result = await check();
      if (result) return result;
    } catch (err) {
      lastErr = err;
    }
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
  throw new Error(
    `pollUntil timed out waiting for ${label}` +
      (lastErr ? `: ${String(lastErr)}` : ''),
  );
};
