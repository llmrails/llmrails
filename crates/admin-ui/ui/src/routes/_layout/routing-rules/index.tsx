import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import { Eraser, Pencil, Plus, Shuffle, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import type { Route as RouteEntity } from '@/lib/api/types';
import { usePurgeCache } from '@/lib/queries/cache';
import { useDeleteRoute, useRoutes } from '@/lib/queries/routes';

export const Route = createFileRoute('/_layout/routing-rules/')({
  component: RoutesListPage,
});

function RoutesListPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data, isLoading, isError } = useRoutes();
  const del = useDeleteRoute();
  const purge = usePurgeCache();

  const rows = (data?.list ?? []).map((entry) => ({
    id: entry.key.replace('/routes/', ''),
    ...entry.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Shuffle className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('routes.title')}</h1>
        </div>
        <Button asChild size="lg" className="ml-auto">
          <Link to="/routing-rules/create">
            <Plus className="mr-1.5 h-4 w-4" />
            {t('routes.add')}
          </Link>
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6">
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">{t('routes.loadError')}</p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('routes.empty')}{' '}
            <Link
              to="/routing-rules/create"
              className="underline underline-offset-2"
            >
              {t('routes.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('routes.col.name')}</th>
                <th className="px-3 py-2 font-medium">
                  {t('routes.col.strategy')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('routes.col.attempts')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('routes.col.features')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id} className="border-b hover:bg-muted/40">
                  <td className="py-2 font-medium">{r.name}</td>
                  <td className="px-3 py-2">
                    <Badge variant="secondary">
                      {r.strategy ?? 'fallback'}
                    </Badge>
                  </td>
                  <td className="px-3 py-2 text-xs text-muted-foreground">
                    {summarizeAttempts(r as RouteEntity)}
                  </td>
                  <td className="px-3 py-2">
                    <FeatureBadges route={r as RouteEntity} />
                  </td>
                  <td className="px-3 py-2 text-right">
                    {r.cache?.enabled && (
                      <Button
                        variant="ghost"
                        size="icon-lg"
                        title={t('routes.purgeCache')}
                        onClick={() => purge.mutate(r.name)}
                        disabled={purge.isPending}
                      >
                        <Eraser />
                      </Button>
                    )}
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      onClick={() =>
                        navigate({
                          to: '/routing-rules/$id',
                          params: { id: r.id },
                        })
                      }
                    >
                      <Pencil />
                    </Button>
                    <Button
                      variant="destructive"
                      size="icon-lg"
                      onClick={() => del.mutate(r.id)}
                    >
                      <Trash2 />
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

function summarizeAttempts(route: RouteEntity): string {
  return route.attempts.map((a) => a.model_name).join(' → ');
}

function FeatureBadges({ route }: { route: RouteEntity }) {
  return (
    <div className="flex items-center gap-1">
      {route.cache?.enabled && <Badge variant="outline">cache</Badge>}
      {route.guardrails?.input?.length ? (
        <Badge variant="outline">
          gr-in:{route.guardrails.input.length}
        </Badge>
      ) : null}
      {route.guardrails?.output?.length ? (
        <Badge variant="outline">
          gr-out:{route.guardrails.output.length}
        </Badge>
      ) : null}
      {route.retry_policy?.max_attempts && (
        <Badge variant="outline">
          retry≤{route.retry_policy.max_attempts}
        </Badge>
      )}
    </div>
  );
}
