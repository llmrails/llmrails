import { randomUUID } from 'node:crypto';

import {
  USERS_URL,
  TEAMS_URL,
  adminGet,
  bearerAuthHeader,
  scimDelete,
  scimGet,
  scimPost,
  startIsolatedAdminApp,
  waitConfigPropagation,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_scim';

const USER_SCHEMA = 'urn:ietf:params:scim:schemas:core:2.0:User';
const GROUP_SCHEMA = 'urn:ietf:params:scim:schemas:core:2.0:Group';
const LIST_SCHEMA = 'urn:ietf:params:scim:api:messages:2.0:ListResponse';

describe('scim users', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('create + get + list + delete user', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const userName = `scim-${randomUUID()}@example.com`;

    const create = await scimPost(
      '/Users',
      {
        schemas: [USER_SCHEMA],
        userName,
        name: { formatted: 'SCIM User' },
        emails: [{ value: userName, primary: true }],
        active: true,
      },
      auth,
    );
    expect(create.status).toBe(201);
    expect(create.data.schemas).toEqual([USER_SCHEMA]);
    expect(create.data.userName).toBe(userName);
    expect(create.data.active).toBe(true);
    const id = create.data.id as string;
    expect(id.length).toBeGreaterThan(0);

    await waitConfigPropagation();

    const got = await scimGet(`/Users/${id}`, auth);
    expect(got.status).toBe(200);
    expect(got.data.userName).toBe(userName);
    expect(got.data.name.formatted).toBe('SCIM User');

    const list = await scimGet('/Users', auth);
    expect(list.status).toBe(200);
    expect(list.data.schemas).toEqual([LIST_SCHEMA]);
    expect(list.data.totalResults).toBe(1);
    expect(list.data.Resources[0].id).toBe(id);

    // The user is the same entity as the admin /users — verify via the admin API.
    const adminList = await adminGet(USERS_URL, auth);
    expect(adminList.data.total).toBe(1);
    expect(adminList.data.list[0].value.email).toBe(userName);

    const del = await scimDelete(`/Users/${id}`, auth);
    expect(del.status).toBe(204);

    const after = await scimGet(`/Users/${id}`, auth);
    expect(after.status).toBe(404);
  });

  test('inactive scim user maps to disabled status', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const create = await scimPost(
      '/Users',
      {
        schemas: [USER_SCHEMA],
        userName: `inactive-${randomUUID()}@example.com`,
        active: false,
      },
      auth,
    );
    expect(create.status).toBe(201);
    expect(create.data.active).toBe(false);

    await waitConfigPropagation();

    const got = await scimGet(`/Users/${create.data.id}`, auth);
    expect(got.data.active).toBe(false);
  });

  test('rejects invalid scim payload', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await scimPost('/Users', { schemas: [USER_SCHEMA] }, auth);
    expect(resp.status).toBe(400);
  });

  test('unauthenticated scim is rejected', async () => {
    const resp = await scimGet('/Users');
    expect(resp.status).toBe(401);
  });
});

describe('scim groups', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('create + get + list + delete group', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const displayName = `team-${randomUUID()}`;

    const create = await scimPost(
      '/Groups',
      {
        schemas: [GROUP_SCHEMA],
        displayName,
        members: [{ value: 'user-id-1' }, { value: 'user-id-2' }],
      },
      auth,
    );
    expect(create.status).toBe(201);
    expect(create.data.displayName).toBe(displayName);
    expect(create.data.members).toHaveLength(2);
    const id = create.data.id as string;

    await waitConfigPropagation();

    const got = await scimGet(`/Groups/${id}`, auth);
    expect(got.status).toBe(200);
    expect(got.data.members.map((m: { value: string }) => m.value)).toEqual([
      'user-id-1',
      'user-id-2',
    ]);

    const list = await scimGet('/Groups', auth);
    expect(list.data.totalResults).toBe(1);

    const adminTeams = await adminGet(TEAMS_URL, auth);
    expect(adminTeams.data.total).toBe(1);
    expect(adminTeams.data.list[0].value.name).toBe(displayName);

    const del = await scimDelete(`/Groups/${id}`, auth);
    expect(del.status).toBe(204);
  });

  test('group not found returns 404', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await scimGet(`/Groups/missing-${randomUUID()}`, auth);
    expect(resp.status).toBe(404);
  });

  test('create group without members is accepted with empty member list', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const create = await scimPost(
      '/Groups',
      { schemas: [GROUP_SCHEMA], displayName: `solo-${randomUUID()}` },
      auth,
    );
    expect(create.status).toBe(201);
    expect(create.data.members).toEqual([]);
  });

  test('SCIM PATCH is not exposed; falls back to 405 from axum router', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const create = await scimPost(
      '/Users',
      {
        schemas: [USER_SCHEMA],
        userName: `patch-${randomUUID()}@example.com`,
        active: true,
      },
      auth,
    );
    expect(create.status).toBe(201);

    // PATCH is intentionally unsupported — IdPs are expected to fall
    // back to PUT (or in our case, the underlying admin /users API).
    const patch = await import('axios').then(({ default: axios }) =>
      axios.request({
        method: 'PATCH',
        url: `http://127.0.0.1:3001/scim/v2/Users/${create.data.id}`,
        headers: { ...auth, 'Content-Type': 'application/json' },
        data: { Operations: [] },
        validateStatus: () => true,
      }),
    );
    expect([404, 405]).toContain(patch.status);
  });
});

describe('scim authentication', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('rejects requests with invalid admin key', async () => {
    const resp = await scimGet('/Users', bearerAuthHeader('wrong-key'));
    expect(resp.status).toBe(401);
    expect(resp.data.error_msg).toBe('Invalid API key');
  });

  test('lists empty users with valid admin key', async () => {
    const resp = await scimGet('/Users', bearerAuthHeader(ADMIN_KEY));
    expect(resp.status).toBe(200);
    expect(resp.data.totalResults).toBe(0);
    expect(resp.data.Resources).toEqual([]);
  });
});
