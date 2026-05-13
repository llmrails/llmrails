import { createFileRoute } from '@tanstack/react-router';
import { Activity, AlertCircle, CheckCircle2, Clock, Gauge } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { useLogs } from '@/lib/queries/logs';
import {
  useObservabilitySummary,
  useProviderHealth,
} from '@/lib/queries/observability';
import type { LogEvent, ProviderState } from '@/lib/api/types';

export const Route = createFileRoute('/_layout/observability')({
  component: ObservabilityPage,
});

const WINDOWS = [
  { value: 60, label: '1m' },
  { value: 300, label: '5m' },
  { value: 900, label: '15m' },
  { value: 3600, label: '1h' },
] as const;

function ObservabilityPage() {
  const { t } = useTranslation();
  const [windowSecs, setWindowSecs] = useState<number>(300);
  // Pull a generous slice — the server caps at the ring size.
  const logs = useLogs({ limit: 10000 });
  const lifetime = useObservabilitySummary();
  const providers = useProviderHealth();

  const filtered = useMemo(() => {
    const cutoff = Math.floor(Date.now() / 1000) - windowSecs;
    return (logs.data?.list ?? []).filter((l) => l.ts >= cutoff);
  }, [logs.data, windowSecs]);

  const summary = useMemo(() => computeSummary(filtered, windowSecs), [
    filtered,
    windowSecs,
  ]);

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Activity className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">
            {t('observability.title')}
          </h1>
        </div>
        <div className="ml-auto flex items-center gap-2">
          {WINDOWS.map((w) => (
            <Button
              key={w.value}
              variant={windowSecs === w.value ? 'default' : 'outline'}
              size="sm"
              onClick={() => setWindowSecs(w.value)}
            >
              {w.label}
            </Button>
          ))}
          <Button
            variant="outline"
            size="sm"
            onClick={() => logs.refetch()}
          >
            {t('common.refresh')}
          </Button>
        </div>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6 space-y-6">
        {providers.data && providers.data.list.length > 0 && (
          <section className="rounded-xl border bg-card">
            <header className="border-b px-4 py-3 text-sm font-semibold">
              {t('observability.providers.title')}
            </header>
            <ul className="divide-y">
              {providers.data.list.map((p) => (
                <li
                  key={p.provider_id}
                  className="flex items-center gap-3 px-4 py-3 text-sm"
                >
                  <ProviderStateDot state={p.state} />
                  <span className="flex-1 font-medium">{p.provider_name}</span>
                  <span className="hidden font-mono text-xs text-muted-foreground md:inline">
                    {p.provider_id.slice(0, 8)}…
                  </span>
                  <Badge variant={badgeVariantForState(p.state)}>
                    {t(`observability.providers.state.${p.state}`)}
                  </Badge>
                  {p.reason && (
                    <span className="hidden max-w-xs truncate text-xs text-muted-foreground lg:inline">
                      {p.reason}
                    </span>
                  )}
                </li>
              ))}
            </ul>
          </section>
        )}
        {lifetime.data && (
          <section className="rounded-xl border bg-card">
            <header className="border-b px-4 py-3 text-sm font-semibold">
              {t('observability.lifetime.title')}
            </header>
            <div className="grid grid-cols-2 gap-3 p-4 md:grid-cols-5">
              <LifetimeCell
                label={t('observability.lifetime.uptime')}
                value={formatDuration(lifetime.data.lifetime.uptime_secs)}
              />
              <LifetimeCell
                label={t('observability.lifetime.requests')}
                value={lifetime.data.lifetime.total_requests.toLocaleString()}
              />
              <LifetimeCell
                label={t('observability.lifetime.errors')}
                value={lifetime.data.lifetime.total_errors.toLocaleString()}
              />
              <LifetimeCell
                label={t('observability.lifetime.tokens')}
                value={(
                  lifetime.data.lifetime.total_input_tokens +
                  lifetime.data.lifetime.total_output_tokens
                ).toLocaleString()}
              />
              <LifetimeCell
                label={t('observability.lifetime.cost')}
                value={`$${lifetime.data.lifetime.total_cost_usd.toFixed(4)}`}
              />
            </div>
          </section>
        )}
        {logs.isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : logs.isError ? (
          <p className="text-sm text-destructive">
            {t('observability.loadError')}
          </p>
        ) : filtered.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('observability.empty')}
          </p>
        ) : (
          <>
            <section className="grid grid-cols-2 gap-3 md:grid-cols-4">
              <Tile
                label={t('observability.tiles.rps')}
                value={summary.rps.toFixed(1)}
                icon={Activity}
              />
              <Tile
                label={t('observability.tiles.errorRate')}
                value={`${summary.errorRate.toFixed(2)}%`}
                icon={summary.errorRate > 0 ? AlertCircle : CheckCircle2}
                tone={summary.errorRate > 1 ? 'danger' : 'normal'}
              />
              <Tile
                label={t('observability.tiles.p50')}
                value={`${summary.latencyP50}ms`}
                icon={Clock}
              />
              <Tile
                label={t('observability.tiles.p99')}
                value={`${summary.latencyP99}ms`}
                icon={Gauge}
                tone={summary.latencyP99 > 2000 ? 'danger' : 'normal'}
              />
            </section>

            <section className="grid grid-cols-1 gap-4 lg:grid-cols-2">
              <Panel
                title={t('observability.panels.topModels')}
                rows={summary.topModels}
                renderValue={(v) => `${v.count.toLocaleString()} (${v.errorRate.toFixed(1)}%)`}
              />
              <Panel
                title={t('observability.panels.topErrors')}
                rows={summary.topErrors}
                renderValue={(v) => v.count.toLocaleString()}
                empty={t('observability.noErrors')}
              />
            </section>

            <section className="rounded-xl border bg-card">
              <header className="border-b px-4 py-3 text-sm font-semibold">
                {t('observability.panels.latencyPercentiles')}
              </header>
              <div className="grid grid-cols-3 gap-3 p-4 text-sm">
                <PercentileCell label="p50" value={summary.latencyP50} />
                <PercentileCell label="p95" value={summary.latencyP95} />
                <PercentileCell label="p99" value={summary.latencyP99} />
              </div>
            </section>

            <p className="text-xs text-muted-foreground">
              {t('observability.windowFooter', {
                count: filtered.length.toLocaleString(),
                window:
                  WINDOWS.find((w) => w.value === windowSecs)?.label ??
                  `${windowSecs}s`,
              })}
            </p>
          </>
        )}
      </div>
    </div>
  );
}

interface SummaryRow {
  key: string;
  count: number;
  errorRate: number;
}

interface Summary {
  rps: number;
  errorRate: number;
  latencyP50: number;
  latencyP95: number;
  latencyP99: number;
  topModels: SummaryRow[];
  topErrors: SummaryRow[];
}

function computeSummary(events: LogEvent[], windowSecs: number): Summary {
  const total = events.length;
  const rps = windowSecs > 0 ? total / windowSecs : 0;
  let errors = 0;
  const modelCounts = new Map<string, { count: number; errors: number }>();
  const errorCounts = new Map<string, number>();
  const latencies: number[] = new Array(total);
  for (let i = 0; i < total; i++) {
    const e = events[i];
    latencies[i] = e.latency_ms;
    if (e.status === 'error') errors++;
    const modelKey = e.model_name || e.requested_model || 'unknown';
    const m = modelCounts.get(modelKey) ?? { count: 0, errors: 0 };
    m.count++;
    if (e.status === 'error') m.errors++;
    modelCounts.set(modelKey, m);
    if (e.status === 'error') {
      const cls = e.error_class || `http_${e.http_status ?? '???'}`;
      errorCounts.set(cls, (errorCounts.get(cls) ?? 0) + 1);
    }
  }
  latencies.sort((a, b) => a - b);
  const errorRate = total > 0 ? (errors / total) * 100 : 0;
  const topModels: SummaryRow[] = [...modelCounts.entries()]
    .map(([key, v]) => ({
      key,
      count: v.count,
      errorRate: v.count > 0 ? (v.errors / v.count) * 100 : 0,
    }))
    .sort((a, b) => b.count - a.count)
    .slice(0, 5);
  const topErrors: SummaryRow[] = [...errorCounts.entries()]
    .map(([key, count]) => ({ key, count, errorRate: 100 }))
    .sort((a, b) => b.count - a.count)
    .slice(0, 5);
  return {
    rps,
    errorRate,
    latencyP50: percentile(latencies, 0.5),
    latencyP95: percentile(latencies, 0.95),
    latencyP99: percentile(latencies, 0.99),
    topModels,
    topErrors,
  };
}

function percentile(sorted: number[], q: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(
    sorted.length - 1,
    Math.max(0, Math.floor(q * sorted.length)),
  );
  return sorted[idx];
}

interface TileProps {
  label: string;
  value: string;
  icon: LucideIcon;
  tone?: 'normal' | 'danger';
}

function Tile({ label, value, icon: Icon, tone = 'normal' }: TileProps) {
  return (
    <div className="rounded-xl border bg-card p-4">
      <div className="flex items-center justify-between">
        <p className="text-xs font-medium text-muted-foreground">{label}</p>
        <Icon
          className={`h-4 w-4 ${
            tone === 'danger' ? 'text-destructive' : 'text-muted-foreground'
          }`}
        />
      </div>
      <p
        className={`mt-2 text-2xl font-semibold tabular-nums ${
          tone === 'danger' ? 'text-destructive' : ''
        }`}
      >
        {value}
      </p>
    </div>
  );
}

interface PanelProps {
  title: string;
  rows: SummaryRow[];
  renderValue: (row: SummaryRow) => string;
  empty?: string;
}

function Panel({ title, rows, renderValue, empty }: PanelProps) {
  return (
    <div className="rounded-xl border bg-card">
      <header className="border-b px-4 py-3 text-sm font-semibold">
        {title}
      </header>
      {rows.length === 0 ? (
        <p className="p-4 text-sm text-muted-foreground">
          {empty ?? '—'}
        </p>
      ) : (
        <ul className="divide-y">
          {rows.map((r) => (
            <li
              key={r.key}
              className="flex items-center gap-3 px-4 py-2 text-sm"
            >
              <span className="flex-1 truncate font-mono text-xs">
                {r.key}
              </span>
              <Badge variant="secondary" className="tabular-nums">
                {renderValue(r)}
              </Badge>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function PercentileCell({ label, value }: { label: string; value: number }) {
  return (
    <div className="rounded-lg border bg-background p-3 text-center">
      <p className="text-xs text-muted-foreground">{label}</p>
      <p className="mt-1 text-xl font-semibold tabular-nums">{value}ms</p>
    </div>
  );
}

function LifetimeCell({ label, value }: { label: string; value: string }) {
  return (
    <div className="rounded-lg border bg-background p-3">
      <p className="text-xs text-muted-foreground">{label}</p>
      <p className="mt-1 text-base font-semibold tabular-nums">{value}</p>
    </div>
  );
}

function ProviderStateDot({ state }: { state: ProviderState }) {
  const cls =
    state === 'healthy'
      ? 'bg-emerald-500'
      : state === 'degraded'
        ? 'bg-amber-500'
        : state === 'down'
          ? 'bg-destructive'
          : 'bg-muted-foreground';
  return <span className={`h-2.5 w-2.5 rounded-full ${cls}`} />;
}

function badgeVariantForState(
  state: ProviderState,
): 'default' | 'secondary' | 'destructive' | 'outline' {
  switch (state) {
    case 'healthy':
      return 'secondary';
    case 'degraded':
      return 'outline';
    case 'down':
      return 'destructive';
    default:
      return 'outline';
  }
}

function formatDuration(secs: number): string {
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m`;
  if (secs < 86400)
    return `${Math.floor(secs / 3600)}h${Math.floor((secs % 3600) / 60)}m`;
  return `${Math.floor(secs / 86400)}d`;
}
