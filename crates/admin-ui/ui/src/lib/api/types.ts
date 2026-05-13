// ── Shared response wrappers ──────────────────────────────────────────────────
export interface ListResponse<T> {
  total: number;
  list: Array<ItemResponse<T>>;
}

export interface ItemResponse<T> {
  key: string;
  value: T;
  created_index?: number;
  modified_index?: number;
}

export interface DeleteResponse {
  deleted: number;
  key: string;
}

export interface ApiError {
  error_msg: string;
}

// ── RateLimit ─────────────────────────────────────────────────────────────────
export interface RateLimit {
  tpm?: number;
  tpd?: number;
  rpm?: number;
  rpd?: number;
  concurrency?: number;
}

export interface Model {
  name: string;
  provider_id: string;
  model: string;
  timeout?: number;
  rate_limit?: RateLimit;
}

export const PROVIDER_TYPE_VARIANTS = [
  'openai',
  'openrouter',
  'cohere',
  'fireworks-ai',
  'groq',
  'xai',
  'mistral',
  'modelscope',
  'modelscope-cn',
  'siliconflow',
  'siliconflow-cn',
  'stepfun',
  'moonshotai',
  'moonshotai-cn',
  'zhipuai',
  'azure',
  'anthropic',
  'gemini',
  'deepseek',
  'bedrock',
] as const;

export type ProviderType = (typeof PROVIDER_TYPE_VARIANTS)[number];

export interface ApiBaseProviderConfig {
  api_key: string;
  api_base?: string;
}

export interface AzureProviderConfig {
  api_key: string;
  api_base: string;
  api_version?: string;
}

export interface BedrockProviderConfig {
  region: string;
  access_key_id: string;
  secret_access_key: string;
  session_token?: string;
  endpoint?: string;
}

export type Provider =
  | {
      name: string;
      type: 'anthropic';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'azure';
      config: AzureProviderConfig;
    }
  | {
      name: string;
      type: 'deepseek';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'gemini';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'openai';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'openrouter';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'cohere';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'fireworks-ai';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'groq';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'xai';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'mistral';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'modelscope';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'modelscope-cn';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'siliconflow';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'siliconflow-cn';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'stepfun';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'moonshotai';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'moonshotai-cn';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'zhipuai';
      config: ApiBaseProviderConfig;
    }
  | {
      name: string;
      type: 'bedrock';
      config: BedrockProviderConfig;
    };

// ── Governance entities ───────────────────────────────────────────────────────
export type UserStatus = 'active' | 'disabled';

export interface User {
  email: string;
  name: string;
  status?: UserStatus;
}

export interface Team {
  name: string;
  owner_user_id?: string;
  members?: string[];
}

export interface Customer {
  name: string;
  contact_email?: string;
  external_id?: string;
}

export interface BusinessUnit {
  name: string;
  customer_ids?: string[];
}

export const PERMISSION_RESOURCES = [
  'apikey',
  'model',
  'route',
  'provider',
  'budget',
  'spend',
  'logs',
  'cache',
  'user',
  'team',
  'customer',
  'business_unit',
  'access_profile',
  'audit_log',
] as const;
export type PermissionResource = (typeof PERMISSION_RESOURCES)[number];

export const PERMISSION_ACTIONS = ['read', 'write', 'delete'] as const;
export type PermissionAction = (typeof PERMISSION_ACTIONS)[number];

export interface Permission {
  resource: PermissionResource;
  actions: PermissionAction[];
}

export interface AccessProfile {
  name: string;
  permissions: Permission[];
}

// ── ApiKey ────────────────────────────────────────────────────────────────────
export interface ApiKey {
  key: string;
  allowed_models: string[];
  rate_limit?: RateLimit;
  /** Optional governance links (added in Phase 3). */
  owner_user_id?: string;
  team_id?: string;
  customer_id?: string;
  access_profile_id?: string;
}

// ── Route ─────────────────────────────────────────────────────────────────────
export type RouteStrategy = 'fallback' | 'weighted';

export interface RouteAttempt {
  model_name: string;
  weight?: number;
}

export interface RouteRetryPolicy {
  max_attempts?: number;
  retry_on?: string[];
}

export interface RouteCacheConfig {
  enabled?: boolean;
  ttl_seconds?: number;
  ignore_fields?: string[];
}

export type GuardrailRule =
  | { kind: 'regex_block'; pattern: string; reason?: string }
  | { kind: 'pii_redact'; categories?: string[] }
  | { kind: 'max_tokens'; max_tokens: number }
  | { kind: 'openai_moderation'; provider_id: string }
  | {
      kind: 'bedrock';
      identifier: string;
      version: string;
      region: string;
      access_key_id: string;
      secret_access_key: string;
      session_token?: string;
      endpoint?: string;
    };

export interface RouteGuardrails {
  input?: GuardrailRule[];
  output?: GuardrailRule[];
}

export interface Route {
  name: string;
  strategy?: RouteStrategy;
  attempts: RouteAttempt[];
  retry_policy?: RouteRetryPolicy;
  cache?: RouteCacheConfig;
  guardrails?: RouteGuardrails;
  mcp_tool_groups?: string[];
  mcp_streaming_passthrough?: boolean;
}

// ── Budget ────────────────────────────────────────────────────────────────────
export type ScopeKind = 'key' | 'model' | 'provider';
export type BudgetAction = 'warn' | 'block';
export type Period = 'daily' | 'monthly';

export interface Budget {
  name: string;
  scope_kind: ScopeKind;
  scope_id: string;
  period: Period;
  limit_usd: number;
  action: BudgetAction;
}

// ── Webhook ───────────────────────────────────────────────────────────────────
export const WEBHOOK_EVENTS = [
  'budget.warn',
  'budget.exceeded',
  'provider.down',
  'provider.recovered',
  'audit.write',
] as const;
export type WebhookEvent = (typeof WEBHOOK_EVENTS)[number];

export interface Webhook {
  name: string;
  url: string;
  events: WebhookEvent[];
  secret?: string;
  enabled?: boolean;
}

// ── LLM logs ──────────────────────────────────────────────────────────────────
export type EventStatus = 'ok' | 'error';

export interface LogEvent {
  request_id: string;
  ts: number;
  latency_ms: number;
  key_id: string;
  requested_model: string;
  model_id: string;
  model_name: string;
  upstream_model: string;
  provider_id: string;
  provider_type: string;
  streamed: boolean;
  input_tokens: number;
  output_tokens: number;
  total_tokens: number;
  cache_read_input_tokens: number;
  cache_creation_input_tokens: number;
  cost_usd?: number | null;
  status: EventStatus;
  error_class?: string;
  http_status?: number;
  request_body?: string;
  response_body?: string;
}

export interface LogsListResponse {
  total: number;
  list: LogEvent[];
}

// ── Audit log ─────────────────────────────────────────────────────────────────
export type AuditAction = 'create' | 'update' | 'delete';

export interface AuditRecord {
  ts: number;
  actor: string;
  action: AuditAction;
  resource: string;
  resource_id?: string;
  path: string;
  status: number;
}

export interface AuditListResponse {
  total: number;
  list: AuditRecord[];
}

// ── Runtime settings ──────────────────────────────────────────────────────────
export interface LoggingSettings {
  ring_capacity: number;
  sample_rate: number;
  audit_ring_capacity: number;
}

export interface OperationsSettings {
  webhook_max_retries: number;
  webhook_backoff_max_secs: number;
  health_probe_interval_secs: number;
}

export interface RuntimeSettings {
  logging: LoggingSettings;
  operations: OperationsSettings;
}

// ── MCP ───────────────────────────────────────────────────────────────────────
export type McpTransport = 'streamable_http' | 'sse';

export interface McpServer {
  name: string;
  description?: string;
  transport: McpTransport;
  url: string;
  headers?: Record<string, string>;
  timeout_ms?: number;
  refresh_interval_secs?: number;
  enabled?: boolean;
}

export interface McpTool {
  name: string;
  description?: string;
  inputSchema?: unknown;
}

export interface ServerToolsResponse {
  server_id: string;
  tools_count: number;
  last_refresh_unix: number;
  last_error?: string | null;
  tools: McpTool[];
}

export interface McpToolGroupServer {
  server_id: string;
  allowed_tools?: string[];
}

export interface McpToolGroup {
  name: string;
  description?: string;
  servers: McpToolGroupServer[];
  enabled?: boolean;
}

export interface McpServerStat {
  server_id: string;
  server_name: string;
  enabled: boolean;
  url: string;
  transport: string;
  last_refresh_unix: number;
  tools_count: number;
  last_error?: string | null;
}

export interface McpStatsResponse {
  servers_total: number;
  servers_enabled: number;
  servers_disabled: number;
  tool_groups_total: number;
  tools_total: number;
  probes_in_error: number;
  servers: McpServerStat[];
}

export interface McpActivityEvent {
  unix_secs: number;
  server_id: string;
  server_name: string;
  tool_name: string;
  duration_ms: number;
  is_error: boolean;
  error_msg?: string;
  source: 'admin' | 'chat' | 'messages' | 'responses' | string;
}

export interface McpActivityListResponse {
  total: number;
  events: McpActivityEvent[];
}

// ── Pricing overrides ─────────────────────────────────────────────────────────
export interface PricingOverride {
  model: string;
  input_per_1m_usd: number;
  output_per_1m_usd: number;
  cache_read_per_1m_usd?: number;
  cache_write_per_1m_usd?: number;
  description?: string;
}

// ── Cluster ───────────────────────────────────────────────────────────────────
export interface ClusterPeer {
  pod_id: string;
  heartbeat_unix: number;
  age_secs: number;
  is_self: boolean;
}

export interface ClusterInfo {
  cluster_enabled: boolean;
  local_pod_id?: string | null;
  pod_count: number;
  etcd_endpoints: string[];
  etcd_prefix: string;
  build_version: string;
  build_git_sha: string;
  peers: ClusterPeer[];
}

// ── Prompts ───────────────────────────────────────────────────────────────────
export interface PromptVariable {
  name: string;
  description?: string;
  required?: boolean;
  default?: string;
}

export interface Prompt {
  name: string;
  body: string;
  description?: string;
  tags?: string[];
  variables?: PromptVariable[];
}

// ── Plugins ───────────────────────────────────────────────────────────────────
export type PluginKind = 'wasm';
export type PluginHook = 'on_request_received';

export type PluginSource =
  | { type: 'bytes'; bytes_base64: string }
  | { type: 'url'; url: string; sha256?: string };

export interface Plugin {
  name: string;
  kind: PluginKind;
  source: PluginSource;
  hooks: PluginHook[];
  enabled?: boolean;
  config?: Record<string, unknown>;
  timeout_ms?: number;
  fail_open?: boolean;
  required?: boolean;
}

export type PluginOutcome =
  | 'ok'
  | 'reject'
  | 'mutate'
  | 'fuel'
  | 'timeout'
  | 'trap'
  | 'oversize'
  | 'bad_response'
  | 'saturated'
  | 'not_configured';

export interface PluginEvent {
  at_ms: number;
  outcome: PluginOutcome;
  elapsed_us: number;
  message?: string;
}

export interface PluginEventsResponse {
  events: PluginEvent[];
}

export interface PluginUploadResponse {
  key: string;
  size: number;
  sha256: string;
}

export type PluginDecisionPayload =
  | { decision: 'continue' }
  | { decision: 'reject'; status: number; reason: string }
  | { decision: 'mutate'; set_headers: [string, string][] };

export interface PluginTestRequest {
  method?: string;
  path?: string;
  headers?: Record<string, string>;
  model?: string;
  api_key_id?: string;
  now_unix?: number;
}

export interface PluginTestResponse {
  decision: PluginDecisionPayload;
  outcome: PluginOutcome;
  elapsed_us: number;
}

// ── Observability ─────────────────────────────────────────────────────────────
export interface LifetimeSnapshot {
  up_since_unix: number;
  uptime_secs: number;
  total_requests: number;
  total_errors: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cost_usd: number;
}

export interface ObservabilitySummary {
  lifetime: LifetimeSnapshot;
}

export type ProviderState = 'healthy' | 'degraded' | 'down' | 'unknown';

export interface ProviderHealthEntry {
  provider_id: string;
  provider_name: string;
  state: ProviderState;
  reason?: string;
}

export interface ProvidersResponse {
  total: number;
  list: ProviderHealthEntry[];
}

// ── Rate-limit stats ──────────────────────────────────────────────────────────
export type RateLimitMetricKind = 'rpm' | 'rpd' | 'tpm' | 'tpd' | 'concurrency';

export interface RateLimitMetricStat {
  metric: RateLimitMetricKind;
  limit: number;
  consumed: number;
  remaining: number;
  window_secs: number;
}

export interface RateLimitScopeStats {
  scope: 'model' | 'apikey';
  id: string;
  display_name: string;
  metrics: RateLimitMetricStat[];
}

export interface RateLimitStatsResponse {
  total: number;
  list: RateLimitScopeStats[];
}

// ── Spend ─────────────────────────────────────────────────────────────────────
export interface ScopeSpend {
  period: Period;
  period_label: string;
  scope_kind: ScopeKind;
  scope_id: string;
  cost_usd: number;
  input_tokens: number;
  output_tokens: number;
  requests: number;
}

export interface SpendClusterStatus {
  enabled: boolean;
  peer_count: number;
}

export interface SpendListResponse {
  total: number;
  list: ScopeSpend[];
  cluster: SpendClusterStatus;
}
