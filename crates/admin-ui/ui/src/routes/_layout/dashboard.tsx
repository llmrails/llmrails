import { Link, createFileRoute } from '@tanstack/react-router';
import {
  Activity,
  AlertCircle,
  Boxes,
  CheckCircle2,
  DollarSign,
  KeyRound,
  LayoutDashboard,
  Server,
  Shuffle,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { useMemo } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { useApiKeys } from '@/lib/queries/apikeys';
import { useLogs } from '@/lib/queries/logs';
import { useModels } from '@/lib/queries/models';
import { useProviders } from '@/lib/queries/providers';
import { useRoutes } from '@/lib/queries/routes';
import { useSpend } from '@/lib/queries/spend';

export const Route = createFileRoute('/_layout/dashboard')({
  component: DashboardPage,
});

function DashboardPage() {
  const { t } = useTranslation();
  const providers = useProviders();
  const models = useModels();
  const apikeys = useApiKeys();
  const routes = useRoutes();
  const dailySpend = useSpend({ period: 'daily' });
  const monthlySpend = useSpend({ period: 'monthly' });
  const recentLogs = useLogs({ limit: 8 });

  const dailyTotals = useMemo(() => {
    const today = new Date().toISOString().slice(0, 10);
    const rows = (dailySpend.data?.list ?? []).filter(
      (r) => r.period_label === today,
    );
    return {
      cost: rows.reduce((s, r) => s + r.cost_usd, 0),
      requests: rows.reduce((s, r) => s + r.requests, 0),
    };
  }, [dailySpend.data]);

  const monthlyTotal = useMemo(() => {
    const month = new Date().toISOString().slice(0, 7);
    return (monthlySpend.data?.list ?? [])
      .filter((r) => r.period_label === month)
      .reduce((s, r) => s + r.cost_usd, 0);
  }, [monthlySpend.data]);

  const logRows = recentLogs.data?.list ?? [];
  const errorRate = useMemo(() => {
    if (logRows.length === 0) return 0;
    return logRows.filter((r) => r.status === 'error').length / logRows.length;
  }, [logRows]);

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <LayoutDashboard className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('dashboard.title')}</h1>
        </div>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6">
        <section className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <Tile
            label={t('dashboard.tiles.costToday')}
            value={`$${dailyTotals.cost.toFixed(2)}`}
            icon={DollarSign}
          />
          <Tile
            label={t('dashboard.tiles.costMonth')}
            value={`$${monthlyTotal.toFixed(2)}`}
            icon={DollarSign}
          />
          <Tile
            label={t('dashboard.tiles.requestsToday')}
            value={dailyTotals.requests.toLocaleString()}
            icon={Activity}
          />
          <Tile
            label={t('dashboard.tiles.errorRate')}
            value={`${(errorRate * 100).toFixed(1)}%`}
            icon={errorRate > 0 ? AlertCircle : CheckCircle2}
            tone={errorRate > 0.05 ? 'danger' : 'normal'}
          />
        </section>

        <section className="mt-6 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <LinkTile
            to="/providers"
            label={t('dashboard.entityTiles.providers')}
            count={providers.data?.total}
            icon={Server}
          />
          <LinkTile
            to="/models"
            label={t('dashboard.entityTiles.models')}
            count={models.data?.total}
            icon={Boxes}
          />
          <LinkTile
            to="/apikeys"
            label={t('dashboard.entityTiles.apikeys')}
            count={apikeys.data?.total}
            icon={KeyRound}
          />
          <LinkTile
            to="/routing-rules"
            label={t('dashboard.entityTiles.routes')}
            count={routes.data?.total}
            icon={Shuffle}
          />
        </section>

        <section className="mt-6 rounded-xl border bg-card">
          <header className="flex items-center justify-between border-b px-4 py-3">
            <h2 className="text-sm font-semibold">
              {t('dashboard.recentActivity')}
            </h2>
            <Link
              to="/logs"
              className="text-xs text-muted-foreground underline-offset-2 hover:underline"
            >
              {t('dashboard.viewAll')}
            </Link>
          </header>
          <div className="overflow-auto">
            {recentLogs.isLoading ? (
              <p className="p-4 text-sm text-muted-foreground">
                {t('common.loading')}
              </p>
            ) : logRows.length === 0 ? (
              <p className="p-4 text-sm text-muted-foreground">
                {t('dashboard.noActivity')}
              </p>
            ) : (
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                    <th className="px-4 py-2 font-medium">
                      {t('logs.col.ts')}
                    </th>
                    <th className="px-3 py-2 font-medium">
                      {t('logs.col.status')}
                    </th>
                    <th className="px-3 py-2 font-medium">
                      {t('logs.col.model')}
                    </th>
                    <th className="px-3 py-2 text-right font-medium">
                      {t('logs.col.latency')}
                    </th>
                    <th className="px-3 py-2 text-right font-medium">
                      {t('logs.col.tokens')}
                    </th>
                    <th className="px-3 py-2 text-right font-medium">
                      {t('logs.col.cost')}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {logRows.map((r) => (
                    <tr key={r.request_id} className="border-b hover:bg-muted/40">
                      <td className="px-4 py-2 font-mono text-xs text-muted-foreground">
                        {new Date(r.ts * 1000).toLocaleTimeString()}
                      </td>
                      <td className="px-3 py-2">
                        <Badge
                          variant={
                            r.status === 'error' ? 'destructive' : 'secondary'
                          }
                        >
                          {r.status}
                        </Badge>
                      </td>
                      <td className="px-3 py-2 font-mono text-xs">
                        {r.model_name || r.requested_model}
                      </td>
                      <td className="px-3 py-2 text-right font-mono">
                        {r.latency_ms}ms
                      </td>
                      <td className="px-3 py-2 text-right font-mono text-xs">
                        {r.input_tokens}/{r.output_tokens}
                      </td>
                      <td className="px-3 py-2 text-right font-mono">
                        {r.cost_usd != null ? `$${r.cost_usd.toFixed(4)}` : '—'}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </section>
      </div>
    </div>
  );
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

interface LinkTileProps {
  to: '/providers' | '/models' | '/apikeys' | '/routing-rules';
  label: string;
  count?: number;
  icon: LucideIcon;
}

function LinkTile({ to, label, count, icon: Icon }: LinkTileProps) {
  return (
    <Link
      to={to}
      className="group rounded-xl border bg-card p-4 transition-colors hover:border-primary/40"
    >
      <div className="flex items-center justify-between">
        <p className="text-xs font-medium text-muted-foreground">{label}</p>
        <Icon className="h-4 w-4 text-muted-foreground group-hover:text-primary" />
      </div>
      <p className="mt-2 text-2xl font-semibold tabular-nums">
        {count ?? '—'}
      </p>
    </Link>
  );
}
