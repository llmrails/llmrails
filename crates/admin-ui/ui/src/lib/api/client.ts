import type {
  AccessProfile,
  ApiError,
  ApiKey,
  AuditListResponse,
  Budget,
  BusinessUnit,
  ClusterInfo,
  Customer,
  DeleteResponse,
  ItemResponse,
  ListResponse,
  LogsListResponse,
  McpActivityListResponse,
  McpServer,
  McpStatsResponse,
  McpToolGroup,
  Model,
  ObservabilitySummary,
  Plugin,
  PluginEventsResponse,
  PluginTestRequest,
  PluginTestResponse,
  PluginUploadResponse,
  PricingOverride,
  Prompt,
  Provider,
  ProvidersResponse,
  RuntimeSettings,
  RateLimitStatsResponse,
  Route,
  ServerToolsResponse,
  SpendListResponse,
  Team,
  User,
  Webhook,
} from './types';

/** Admin API base URL — proxied via Vite dev-server to avoid CORS */
const BASE = '/llmrails/admin';

export class ApiClientError extends Error {
  readonly status: number;
  readonly body: ApiError;

  constructor(status: number, body: ApiError) {
    super(body.error_msg);
    this.name = 'ApiClientError';
    this.status = status;
    this.body = body;
  }
}

async function request<T>(
  method: string,
  path: string,
  adminKey: string,
  body?: unknown,
): Promise<T> {
  const res = await fetch(`${BASE}${path}`, {
    method,
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${adminKey}`,
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });

  if (!res.ok) {
    let errBody: ApiError = { error_msg: res.statusText };
    try {
      errBody = await res.json();
    } catch {
      /* ignore */
    }
    throw new ApiClientError(res.status, errBody);
  }

  if (res.status === 204) return undefined as T;
  return res.json() as Promise<T>;
}

// ── Models ────────────────────────────────────────────────────────────────────
export const modelsApi = {
  list: (adminKey: string) =>
    request<ListResponse<Model>>('GET', '/models', adminKey),

  get: (adminKey: string, id: string) =>
    request<ItemResponse<Model>>('GET', `/models/${id}`, adminKey),

  create: (adminKey: string, data: Model) =>
    request<ItemResponse<Model>>('POST', '/models', adminKey, data),

  update: (adminKey: string, id: string, data: Model) =>
    request<ItemResponse<Model>>('PUT', `/models/${id}`, adminKey, data),

  delete: (adminKey: string, id: string) =>
    request<DeleteResponse>('DELETE', `/models/${id}`, adminKey),
};

// ── Providers ────────────────────────────────────────────────────────────────
export const providersApi = {
  list: (adminKey: string) =>
    request<ListResponse<Provider>>('GET', '/providers', adminKey),

  get: (adminKey: string, id: string) =>
    request<ItemResponse<Provider>>('GET', `/providers/${id}`, adminKey),

  create: (adminKey: string, data: Provider) =>
    request<ItemResponse<Provider>>('POST', '/providers', adminKey, data),

  update: (adminKey: string, id: string, data: Provider) =>
    request<ItemResponse<Provider>>('PUT', `/providers/${id}`, adminKey, data),

  delete: (adminKey: string, id: string) =>
    request<DeleteResponse>('DELETE', `/providers/${id}`, adminKey),
};

// ── ApiKeys ───────────────────────────────────────────────────────────────────
export const apiKeysApi = {
  list: (adminKey: string) =>
    request<ListResponse<ApiKey>>('GET', '/apikeys', adminKey),

  get: (adminKey: string, id: string) =>
    request<ItemResponse<ApiKey>>('GET', `/apikeys/${id}`, adminKey),

  create: (adminKey: string, data: ApiKey) =>
    request<ItemResponse<ApiKey>>('POST', '/apikeys', adminKey, data),

  update: (adminKey: string, id: string, data: ApiKey) =>
    request<ItemResponse<ApiKey>>('PUT', `/apikeys/${id}`, adminKey, data),

  delete: (adminKey: string, id: string) =>
    request<DeleteResponse>('DELETE', `/apikeys/${id}`, adminKey),
};

// ── Routes ───────────────────────────────────────────────────────────────────
export const routesApi = {
  list: (adminKey: string) =>
    request<ListResponse<Route>>('GET', '/routes', adminKey),
  get: (adminKey: string, id: string) =>
    request<ItemResponse<Route>>('GET', `/routes/${id}`, adminKey),
  create: (adminKey: string, data: Route) =>
    request<ItemResponse<Route>>('POST', '/routes', adminKey, data),
  update: (adminKey: string, id: string, data: Route) =>
    request<ItemResponse<Route>>('PUT', `/routes/${id}`, adminKey, data),
  delete: (adminKey: string, id: string) =>
    request<DeleteResponse>('DELETE', `/routes/${id}`, adminKey),
};

// ── Budgets ──────────────────────────────────────────────────────────────────
export const budgetsApi = {
  list: (adminKey: string) =>
    request<ListResponse<Budget>>('GET', '/budgets', adminKey),
  get: (adminKey: string, id: string) =>
    request<ItemResponse<Budget>>('GET', `/budgets/${id}`, adminKey),
  create: (adminKey: string, data: Budget) =>
    request<ItemResponse<Budget>>('POST', '/budgets', adminKey, data),
  update: (adminKey: string, id: string, data: Budget) =>
    request<ItemResponse<Budget>>('PUT', `/budgets/${id}`, adminKey, data),
  delete: (adminKey: string, id: string) =>
    request<DeleteResponse>('DELETE', `/budgets/${id}`, adminKey),
};

// ── Webhooks ─────────────────────────────────────────────────────────────────
export const webhooksApi = {
  list: (adminKey: string) =>
    request<ListResponse<Webhook>>('GET', '/webhooks', adminKey),
  get: (adminKey: string, id: string) =>
    request<ItemResponse<Webhook>>('GET', `/webhooks/${id}`, adminKey),
  create: (adminKey: string, data: Webhook) =>
    request<ItemResponse<Webhook>>('POST', '/webhooks', adminKey, data),
  update: (adminKey: string, id: string, data: Webhook) =>
    request<ItemResponse<Webhook>>('PUT', `/webhooks/${id}`, adminKey, data),
  delete: (adminKey: string, id: string) =>
    request<DeleteResponse>('DELETE', `/webhooks/${id}`, adminKey),
};

// ── Logs / Audit / Spend / Cache (read-only / actions) ───────────────────────
export const logsApi = {
  list: (
    adminKey: string,
    params: {
      limit?: number;
      offset?: number;
      status?: 'ok' | 'error';
      model_name?: string;
      requested_model?: string;
      key_id?: string;
      provider_id?: string;
      contains?: string;
      since_ts?: number;
      until_ts?: number;
    } = {},
  ) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    const path = qs.toString() ? `/logs?${qs}` : '/logs';
    return request<LogsListResponse>('GET', path, adminKey);
  },
};

export const auditApi = {
  list: (
    adminKey: string,
    params: { limit?: number; actor?: string; resource?: string } = {},
  ) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    const path = qs.toString() ? `/audit?${qs}` : '/audit';
    return request<AuditListResponse>('GET', path, adminKey);
  },
};

export const spendApi = {
  list: (
    adminKey: string,
    period: 'daily' | 'monthly',
    params: { scope_kind?: 'key' | 'model' | 'provider'; scope_id?: string } = {},
  ) => {
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    const path = qs.toString() ? `/spend/${period}?${qs}` : `/spend/${period}`;
    return request<SpendListResponse>('GET', path, adminKey);
  },
};

export const clusterApi = {
  info: (adminKey: string) =>
    request<ClusterInfo>('GET', '/cluster/info', adminKey),
};

export const settingsApi = {
  getRuntime: (adminKey: string) =>
    request<RuntimeSettings>('GET', '/settings/runtime', adminKey),
  putRuntime: (adminKey: string, data: RuntimeSettings) =>
    request<RuntimeSettings>('PUT', '/settings/runtime', adminKey, data),
};

export const observabilityApi = {
  summary: (adminKey: string) =>
    request<ObservabilitySummary>('GET', '/observability/summary', adminKey),
  providers: (adminKey: string) =>
    request<ProvidersResponse>('GET', '/observability/providers', adminKey),
};

export const ratelimitApi = {
  stats: (adminKey: string, scope: 'model' | 'apikey' = 'model') =>
    request<RateLimitStatsResponse>(
      'GET',
      `/ratelimit/stats?scope=${scope}`,
      adminKey,
    ),
};

export const cacheApi = {
  purge: (adminKey: string, route_name?: string) => {
    const path = route_name
      ? `/cache/purge?route_name=${encodeURIComponent(route_name)}`
      : '/cache/purge';
    return request<{ purged: number }>('POST', path, adminKey);
  },
};

// ── Governance entities ──────────────────────────────────────────────────────
function entityApi<T>(prefix: string) {
  return {
    list: (adminKey: string) =>
      request<ListResponse<T>>('GET', prefix, adminKey),
    get: (adminKey: string, id: string) =>
      request<ItemResponse<T>>('GET', `${prefix}/${id}`, adminKey),
    create: (adminKey: string, data: T) =>
      request<ItemResponse<T>>('POST', prefix, adminKey, data),
    update: (adminKey: string, id: string, data: T) =>
      request<ItemResponse<T>>('PUT', `${prefix}/${id}`, adminKey, data),
    delete: (adminKey: string, id: string) =>
      request<DeleteResponse>('DELETE', `${prefix}/${id}`, adminKey),
  };
}

export const pluginsApi = {
  ...entityApi<Plugin>('/plugins'),

  upload: async (adminKey: string, id: string, file: File): Promise<PluginUploadResponse> => {
    const form = new FormData();
    form.append('file', file);
    const res = await fetch(`${BASE}/plugins/${id}/upload`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${adminKey}` },
      body: form,
    });
    if (!res.ok) {
      let errBody: ApiError = { error_msg: res.statusText };
      try {
        errBody = await res.json();
      } catch {
        /* ignore */
      }
      throw new ApiClientError(res.status, errBody);
    }
    return res.json() as Promise<PluginUploadResponse>;
  },

  events: (adminKey: string, id: string) =>
    request<PluginEventsResponse>('GET', `/plugins/${id}/events`, adminKey),

  test: (adminKey: string, id: string, envelope: PluginTestRequest) =>
    request<PluginTestResponse>('POST', `/plugins/${id}/test`, adminKey, envelope),
};
export const pricingApi = entityApi<PricingOverride>('/pricing');
export const promptsApi = entityApi<Prompt>('/prompts');

export const mcpServersApi = {
  ...entityApi<McpServer>('/mcp/servers'),
  tools: (adminKey: string, id: string) =>
    request<ServerToolsResponse>('GET', `/mcp/servers/${id}/tools`, adminKey),
  probe: (adminKey: string, id: string) =>
    request<ServerToolsResponse>('POST', `/mcp/servers/${id}/probe`, adminKey),
};

export const mcpStatsApi = {
  get: (adminKey: string) =>
    request<McpStatsResponse>('GET', '/mcp/stats', adminKey),
};

export const mcpActivityApi = {
  list: (adminKey: string, limit = 100) =>
    request<McpActivityListResponse>(
      'GET',
      `/mcp/activity?limit=${limit}`,
      adminKey,
    ),
};

export const mcpToolGroupsApi = entityApi<McpToolGroup>('/mcp/tool-groups');
export const usersApi = entityApi<User>('/users');
export const teamsApi = entityApi<Team>('/teams');
export const customersApi = entityApi<Customer>('/customers');
export const businessUnitsApi = entityApi<BusinessUnit>('/business_units');
export const accessProfilesApi = entityApi<AccessProfile>('/access_profiles');
