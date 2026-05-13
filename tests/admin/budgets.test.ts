import { randomUUID } from 'node:crypto';

import {
  BUDGETS_URL,
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_budgets';

describe('admin budgets', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('full crud cycle', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const name = `budget-${randomUUID()}`;

    const before = await adminGet(BUDGETS_URL, auth);
    expect(before.status).toBe(200);
    expect(before.data.total).toBe(0);

    const created = await adminPost(
      BUDGETS_URL,
      {
        name,
        scope_kind: 'key',
        scope_id: 'placeholder-id',
        period: 'daily',
        limit_usd: 1.5,
        action: 'block',
      },
      auth,
    );
    expect(created.status).toBe(201);
    const id = extractIdFromStorageKey(created.data.key);

    const updated = await adminPut(
      `${BUDGETS_URL}/${id}`,
      {
        name,
        scope_kind: 'key',
        scope_id: 'placeholder-id',
        period: 'monthly',
        limit_usd: 9.99,
        action: 'warn',
      },
      auth,
    );
    expect(updated.status).toBe(200);
    expect(updated.data.value.period).toBe('monthly');
    expect(updated.data.value.action).toBe('warn');

    const deleted = await adminDelete(`${BUDGETS_URL}/${id}`, auth);
    expect(deleted.status).toBe(200);
  });

  test('rejects duplicate name', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const name = `dup-budget-${randomUUID()}`;
    const body = {
      name,
      scope_kind: 'key' as const,
      scope_id: 'x',
      period: 'daily' as const,
      limit_usd: 1,
      action: 'block' as const,
    };
    const first = await adminPost(BUDGETS_URL, body, auth);
    expect(first.status).toBe(201);

    const dup = await adminPost(BUDGETS_URL, body, auth);
    expect(dup.status).toBe(400);
    expect(dup.data.error_msg).toBe('Budget name already exists');
  });

  test('schema rejects unknown scope_kind', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      BUDGETS_URL,
      {
        name: `bad-${randomUUID()}`,
        scope_kind: 'team',
        scope_id: 'x',
        period: 'daily',
        limit_usd: 1,
        action: 'block',
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });

  test('schema rejects negative limit', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminPost(
      BUDGETS_URL,
      {
        name: `neg-${randomUUID()}`,
        scope_kind: 'key',
        scope_id: 'x',
        period: 'daily',
        limit_usd: -1,
        action: 'block',
      },
      auth,
    );
    expect(resp.status).toBe(400);
  });
});
