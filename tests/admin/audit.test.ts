import { randomUUID } from 'node:crypto';

import {
  adminDelete,
  adminGet,
  adminPost,
  adminPut,
  bearerAuthHeader,
  extractIdFromStorageKey,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_audit';

interface AuditRecord {
  actor: string;
  action: string;
  resource: string;
  resource_id?: string;
  path: string;
  status: number;
  ts: number;
}

describe('admin audit log', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('records create / update / delete with stable actor fingerprint', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    const created = await adminPost(
      '/apikeys',
      { key: `sk-audit-${randomUUID()}`, allowed_models: [] },
      auth,
    );
    expect(created.status).toBe(201);
    const id = extractIdFromStorageKey(created.data.key);

    const updated = await adminPut(
      `/apikeys/${id}`,
      { key: `sk-audit-renamed-${randomUUID()}`, allowed_models: ['m1'] },
      auth,
    );
    expect(updated.status).toBe(200);

    const deleted = await adminDelete(`/apikeys/${id}`, auth);
    expect(deleted.status).toBe(200);

    const audit = await adminGet('/audit', auth);
    expect(audit.status).toBe(200);
    expect(Array.isArray(audit.data.list)).toBe(true);
    expect(audit.data.total).toBeGreaterThanOrEqual(3);

    const records: AuditRecord[] = audit.data.list;
    const recordsForResource = records.filter((r) => r.resource === 'apikeys');
    const actions = recordsForResource.map((r) => r.action);
    expect(actions).toContain('create');
    expect(actions).toContain('update');
    expect(actions).toContain('delete');

    // Same actor (admin key) across writes — fingerprint is 8 hex chars.
    const actor = recordsForResource[0].actor;
    expect(actor).toMatch(/^[a-f0-9]{8}$/);
    expect(recordsForResource.every((r) => r.actor === actor)).toBe(true);

    // Reads are not audited.
    expect(records.every((r) => r.action !== 'read')).toBe(true);
  });

  test('filters by resource and limit', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    await adminPost(
      '/apikeys',
      { key: `sk-a-${randomUUID()}`, allowed_models: [] },
      auth,
    );
    await adminPost(
      '/apikeys',
      { key: `sk-b-${randomUUID()}`, allowed_models: [] },
      auth,
    );
    await adminPost(
      '/customers',
      { name: `c-${randomUUID()}` },
      auth,
    );

    const apikeyAudit = await adminGet('/audit?resource=apikeys', auth);
    expect(apikeyAudit.status).toBe(200);
    expect(apikeyAudit.data.total).toBeGreaterThanOrEqual(2);
    expect(
      (apikeyAudit.data.list as AuditRecord[]).every(
        (r) => r.resource === 'apikeys',
      ),
    ).toBe(true);

    const limited = await adminGet('/audit?resource=apikeys&limit=1', auth);
    expect(limited.data.list).toHaveLength(1);
    expect(limited.data.total).toBe(1);
  });

  test('failed writes are still audited with the returned status', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    // Schema-rejected payload.
    const bad = await adminPost('/budgets', { name: 'x' }, auth);
    expect(bad.status).toBe(400);

    const audit = await adminGet('/audit?resource=budgets', auth);
    const records: AuditRecord[] = audit.data.list;
    expect(records.length).toBeGreaterThanOrEqual(1);
    expect(records[0].status).toBe(400);
    expect(records[0].action).toBe('create');
  });
});
