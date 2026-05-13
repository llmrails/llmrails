import { createFileRoute } from '@tanstack/react-router';
import { CheckCircle2, Database, Server, XCircle } from 'lucide-react';
import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, clusterApi } from '@/lib/api/client';

export const Route = createFileRoute('/_layout/cluster')({
  component: ClusterPage,
});

function useClusterInfo() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: ['cluster-info'] as const,
    queryFn: () => clusterApi.info(key!),
    enabled: !!key,
    refetchInterval: 5000,
    retry: (count, err) => {
      if (err instanceof ApiClientError && err.status === 401) {
        openModal();
        return false;
      }
      return count < 2;
    },
  });
}

function ClusterPage() {
  const { t } = useTranslation();
  const { data, isLoading, isError, refetch } = useClusterInfo();

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Server className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('cluster.title')}</h1>
        </div>
        <Button
          variant="outline"
          size="sm"
          className="ml-auto"
          onClick={() => refetch()}
        >
          {t('common.refresh')}
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6 space-y-6">
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError || !data ? (
          <p className="text-sm text-destructive">{t('cluster.loadError')}</p>
        ) : (
          <>
            <section className="grid grid-cols-2 gap-3 md:grid-cols-4">
              <Tile
                label={t('cluster.tiles.mode')}
                value={
                  data.cluster_enabled
                    ? t('cluster.mode.distributed')
                    : t('cluster.mode.singleNode')
                }
                tone={data.cluster_enabled ? 'good' : 'neutral'}
              />
              <Tile
                label={t('cluster.tiles.podCount')}
                value={data.pod_count.toString()}
              />
              <Tile
                label={t('cluster.tiles.podId')}
                value={
                  data.local_pod_id
                    ? `${data.local_pod_id.slice(0, 8)}…`
                    : '—'
                }
                mono
              />
              <Tile
                label={t('cluster.tiles.version')}
                value={`v${data.build_version} (${data.build_git_sha.slice(0, 7)})`}
                mono
              />
            </section>

            <section className="rounded-xl border bg-card">
              <header className="flex items-center gap-2 border-b px-4 py-3">
                <Database className="h-4 w-4 text-muted-foreground" />
                <h2 className="text-sm font-semibold">{t('cluster.etcd.title')}</h2>
              </header>
              <div className="space-y-1 p-4 text-sm">
                <div className="flex items-center gap-2">
                  <span className="w-32 text-xs text-muted-foreground">
                    {t('cluster.etcd.endpoints')}
                  </span>
                  <span className="font-mono text-xs">
                    {data.etcd_endpoints.join(', ') || '—'}
                  </span>
                </div>
                <div className="flex items-center gap-2">
                  <span className="w-32 text-xs text-muted-foreground">
                    {t('cluster.etcd.prefix')}
                  </span>
                  <span className="font-mono text-xs">{data.etcd_prefix}</span>
                </div>
              </div>
            </section>

            <section className="rounded-xl border bg-card">
              <header className="flex items-center justify-between border-b px-4 py-3">
                <h2 className="text-sm font-semibold">
                  {t('cluster.peers.title')}
                </h2>
                <Badge variant="secondary">{data.peers.length}</Badge>
              </header>
              {!data.cluster_enabled ? (
                <p className="p-4 text-sm text-muted-foreground">
                  {t('cluster.peers.disabled')}
                </p>
              ) : data.peers.length === 0 ? (
                <p className="p-4 text-sm text-muted-foreground">
                  {t('cluster.peers.none')}
                </p>
              ) : (
                <table className="w-full text-sm">
                  <thead>
                    <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                      <th className="px-4 py-2 font-medium">
                        {t('cluster.peers.col.podId')}
                      </th>
                      <th className="px-3 py-2 font-medium">
                        {t('cluster.peers.col.age')}
                      </th>
                      <th className="px-3 py-2 font-medium">
                        {t('cluster.peers.col.state')}
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.peers.map((p) => (
                      <tr key={p.pod_id} className="border-b hover:bg-muted/40">
                        <td className="px-4 py-2 font-mono text-xs">
                          {p.pod_id}
                          {p.is_self && (
                            <Badge variant="secondary" className="ml-2">
                              {t('cluster.peers.self')}
                            </Badge>
                          )}
                        </td>
                        <td className="px-3 py-2 font-mono text-xs">
                          {p.age_secs}s
                        </td>
                        <td className="px-3 py-2">
                          {p.age_secs <= 10 ? (
                            <span className="inline-flex items-center gap-1 text-xs text-emerald-600 dark:text-emerald-400">
                              <CheckCircle2 className="h-3.5 w-3.5" />
                              {t('cluster.peers.live')}
                            </span>
                          ) : (
                            <span className="inline-flex items-center gap-1 text-xs text-muted-foreground">
                              <XCircle className="h-3.5 w-3.5" />
                              {t('cluster.peers.stale')}
                            </span>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </section>
          </>
        )}
      </div>
    </div>
  );
}

interface TileProps {
  label: string;
  value: string;
  tone?: 'good' | 'neutral';
  mono?: boolean;
}

function Tile({ label, value, tone = 'neutral', mono }: TileProps) {
  return (
    <div className="rounded-xl border bg-card p-4">
      <p className="text-xs font-medium text-muted-foreground">{label}</p>
      <p
        className={`mt-2 text-xl font-semibold ${
          mono ? 'font-mono text-sm' : ''
        } ${tone === 'good' ? 'text-emerald-600 dark:text-emerald-400' : ''}`}
      >
        {value}
      </p>
    </div>
  );
}
