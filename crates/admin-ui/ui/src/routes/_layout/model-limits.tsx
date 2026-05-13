import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import { Pencil, Sliders } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { useModels } from '@/lib/queries/models';
import { useRatelimitStats } from '@/lib/queries/ratelimit';
import type { RateLimitMetricStat } from '@/lib/api/types';

export const Route = createFileRoute('/_layout/model-limits')({
  component: ModelLimitsPage,
});

const METRIC_ORDER: RateLimitMetricStat['metric'][] = [
  'rpm',
  'rpd',
  'tpm',
  'tpd',
  'concurrency',
];

function ModelLimitsPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const stats = useRatelimitStats('model');
  const models = useModels();

  const rows = stats.data?.list ?? [];

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Sliders className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('modelLimits.title')}</h1>
        </div>
        <Button
          variant="outline"
          size="sm"
          className="ml-auto"
          onClick={() => stats.refetch()}
        >
          {t('common.refresh')}
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6">
        <p className="mb-4 text-sm text-muted-foreground">
          {t('modelLimits.intro')}
        </p>

        {stats.isLoading || models.isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : stats.isError ? (
          <p className="text-sm text-destructive">
            {t('modelLimits.loadError')}
          </p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('modelLimits.empty')}{' '}
            <Link to="/models" className="underline underline-offset-2">
              {t('modelLimits.emptyAction')}
            </Link>
          </p>
        ) : (
          <div className="space-y-3">
            {rows.map((row) => {
              const sorted = [...row.metrics].sort(
                (a, b) =>
                  METRIC_ORDER.indexOf(a.metric) -
                  METRIC_ORDER.indexOf(b.metric),
              );
              return (
                <article
                  key={row.id}
                  className="rounded-xl border bg-card p-4"
                >
                  <header className="flex items-center justify-between">
                    <div>
                      <h2 className="text-sm font-semibold">
                        {row.display_name}
                      </h2>
                      <p className="font-mono text-xs text-muted-foreground">
                        {row.id}
                      </p>
                    </div>
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      title={t('common.edit')}
                      onClick={() =>
                        navigate({ to: '/models/$id', params: { id: row.id } })
                      }
                    >
                      <Pencil />
                    </Button>
                  </header>
                  <div className="mt-3 grid grid-cols-1 gap-3 md:grid-cols-2 lg:grid-cols-3">
                    {sorted.map((m) => (
                      <MetricCard key={m.metric} m={m} />
                    ))}
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}

function MetricCard({ m }: { m: RateLimitMetricStat }) {
  const pct = m.limit === 0 ? 0 : Math.min(100, (m.consumed / m.limit) * 100);
  const tone =
    pct >= 95
      ? 'bg-destructive'
      : pct >= 75
        ? 'bg-amber-500'
        : 'bg-emerald-500';
  return (
    <div className="rounded-lg border bg-background p-3">
      <div className="flex items-center justify-between">
        <Badge variant="secondary" className="font-mono text-[10px]">
          {m.metric}
        </Badge>
        <span className="font-mono text-xs text-muted-foreground">
          {m.consumed.toLocaleString()} / {m.limit.toLocaleString()}
        </span>
      </div>
      <div className="mt-2 h-1.5 w-full overflow-hidden rounded-full bg-muted">
        <div
          className={`h-full transition-all ${tone}`}
          style={{ width: `${pct}%` }}
        />
      </div>
      <p className="mt-1 text-[10px] text-muted-foreground">
        {pct.toFixed(0)}%
      </p>
    </div>
  );
}
