import { Link, createFileRoute } from '@tanstack/react-router';
import { Database, Trash2 } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { usePurgeCache } from '@/lib/queries/cache';
import { useRoutes } from '@/lib/queries/routes';

export const Route = createFileRoute('/_layout/settings/caching')({
  component: CachingPage,
});

function CachingPage() {
  const { t } = useTranslation();
  const { data, isLoading } = useRoutes();
  const purge = usePurgeCache();
  const [lastPurge, setLastPurge] = useState<{
    label: string;
    count: number;
  } | null>(null);

  const rows = (data?.list ?? []).map((entry) => ({
    id: entry.key.replace('/routes/', ''),
    ...entry.value,
  }));
  const cachedRoutes = rows.filter((r) => r.cache?.enabled);

  async function purgeAll() {
    if (!confirm(t('caching.confirmPurgeAll'))) return;
    const res = await purge.mutateAsync(undefined);
    setLastPurge({ label: t('caching.allLabel'), count: res.purged });
  }

  async function purgeRoute(name: string) {
    const res = await purge.mutateAsync(name);
    setLastPurge({ label: name, count: res.purged });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Database className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('caching.title')}</h1>
        </div>
        <Button
          variant="destructive"
          size="lg"
          className="ml-auto"
          onClick={purgeAll}
          disabled={purge.isPending}
        >
          <Trash2 className="mr-1.5 h-4 w-4" />
          {t('caching.purgeAll')}
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6">
        {lastPurge && (
          <div className="mb-4 rounded-md border bg-card p-3 text-sm">
            {t('caching.purgedNotice', {
              count: lastPurge.count,
              label: lastPurge.label,
            })}
          </div>
        )}

        <p className="mb-4 text-sm text-muted-foreground">
          {t('caching.intro')}
        </p>

        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : cachedRoutes.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('caching.empty')}{' '}
            <Link
              to="/routing-rules"
              className="underline underline-offset-2"
            >
              {t('caching.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('caching.col.route')}</th>
                <th className="px-3 py-2 font-medium">{t('caching.col.ttl')}</th>
                <th className="px-3 py-2 font-medium">
                  {t('caching.col.ignoreFields')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {cachedRoutes.map((r) => (
                <tr key={r.id} className="border-b hover:bg-muted/40">
                  <td className="py-2 font-medium">{r.name}</td>
                  <td className="px-3 py-2 font-mono text-xs">
                    {r.cache?.ttl_seconds
                      ? `${r.cache.ttl_seconds}s`
                      : t('caching.defaultTtl')}
                  </td>
                  <td className="px-3 py-2 text-xs text-muted-foreground">
                    {r.cache?.ignore_fields?.length ? (
                      r.cache.ignore_fields.map((f) => (
                        <Badge
                          key={f}
                          variant="outline"
                          className="mr-1 font-mono text-[10px]"
                        >
                          {f}
                        </Badge>
                      ))
                    ) : (
                      <span>—</span>
                    )}
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() => purgeRoute(r.name)}
                      disabled={purge.isPending}
                    >
                      <Trash2 className="mr-1.5 h-3.5 w-3.5" />
                      {t('caching.purgeRoute')}
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}
