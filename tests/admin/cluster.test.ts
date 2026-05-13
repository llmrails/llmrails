import {
  adminGet,
  bearerAuthHeader,
  startIsolatedAdminApp,
} from '../utils/admin.js';
import { App } from '../utils/setup.js';

const ADMIN_KEY = 'test_admin_key_cluster';

describe('cluster info (single-node default)', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY);
  });

  afterEach(async () => await server?.exit());

  test('reports cluster_enabled=false and no peers', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/cluster/info', auth);

    expect(resp.status).toBe(200);
    expect(resp.data.cluster_enabled).toBe(false);
    expect(Array.isArray(resp.data.peers)).toBe(true);
    expect(resp.data.peers).toHaveLength(0);
    // `pod_count()` is always ≥ 1: it falls back to a literal 1 when the
    // cluster registry isn't running (single-node mode).
    expect(resp.data.pod_count).toBe(1);
    expect(resp.data.local_pod_id).toBeNull();
    expect(Array.isArray(resp.data.etcd_endpoints)).toBe(true);
    expect(resp.data.etcd_endpoints.length).toBeGreaterThan(0);
    expect(typeof resp.data.etcd_prefix).toBe('string');
    expect(typeof resp.data.build_version).toBe('string');
    expect(typeof resp.data.build_git_sha).toBe('string');
  });

  test('spend endpoint reports single-node cluster status', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/spend/daily', auth);
    expect(resp.status).toBe(200);
    expect(resp.data.cluster).toBeDefined();
    expect(resp.data.cluster.enabled).toBe(false);
    expect(resp.data.cluster.peer_count).toBe(0);
  });
});

describe('cluster info with cluster.enabled=true', () => {
  let server: App | undefined;

  beforeEach(async () => {
    server = await startIsolatedAdminApp(ADMIN_KEY, { clusterEnabled: true });
  });

  afterEach(async () => await server?.exit());

  test('reports cluster_enabled=true and self pod present', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);

    // Give the pod-registry heartbeat a moment to land in etcd.
    await new Promise((resolve) => setTimeout(resolve, 1500));

    const resp = await adminGet('/cluster/info', auth);
    expect(resp.status).toBe(200);
    expect(resp.data.cluster_enabled).toBe(true);
    expect(typeof resp.data.local_pod_id).toBe('string');
    expect(String(resp.data.local_pod_id).length).toBeGreaterThan(0);
    const peers: Array<{ pod_id: string; is_self: boolean; age_secs: number }> =
      resp.data.peers;
    expect(peers.length).toBeGreaterThanOrEqual(1);
    expect(peers.some((p) => p.is_self === true)).toBe(true);
    expect(peers.every((p) => Number.isFinite(p.age_secs))).toBe(true);
  });

  test('spend endpoint advertises cluster mode', async () => {
    const auth = bearerAuthHeader(ADMIN_KEY);
    const resp = await adminGet('/spend/daily', auth);
    expect(resp.data.cluster.enabled).toBe(true);
  });
});
