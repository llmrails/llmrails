import { createFileRoute } from '@tanstack/react-router';
import { DollarSign } from 'lucide-react';
import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { useSpend } from '@/lib/queries/spend';
import type { Period, ScopeKind } from '@/lib/api/types';

export const Route = createFileRoute('/_layout/spend')({
  component: SpendPage,
});

const ALL_SCOPES = 'all' as const;

function SpendPage() {
  const { t } = useTranslation();
  const [period, setPeriod] = useState<Period>('daily');
  const [scopeKind, setScopeKind] = useState<ScopeKind | typeof ALL_SCOPES>(
    ALL_SCOPES,
  );
  const [scopeId, setScopeId] = useState('');

  const { data, isLoading, isError, refetch } = useSpend({
    period,
    scope_kind: scopeKind === ALL_SCOPES ? undefined : scopeKind,
    scope_id: scopeId.trim() || undefined,
  });

  const totals = useMemo(() => {
    const rows = data?.list ?? [];
    return {
      cost: rows.reduce((sum, r) => sum + r.cost_usd, 0),
      requests: rows.reduce((sum, r) => sum + r.requests, 0),
      input: rows.reduce((sum, r) => sum + r.input_tokens, 0),
      output: rows.reduce((sum, r) => sum + r.output_tokens, 0),
    };
  }, [data]);

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <DollarSign className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('spend.title')}</h1>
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

      <div className="flex flex-wrap items-end gap-3 border-b bg-muted/10 px-6 py-4">
        <div className="space-y-1">
          <p className="text-xs font-medium text-muted-foreground">
            {t('spend.filter.period')}
          </p>
          <Select value={period} onValueChange={(v) => setPeriod(v as Period)}>
            <SelectTrigger className="w-32">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="daily">daily</SelectItem>
              <SelectItem value="monthly">monthly</SelectItem>
            </SelectContent>
          </Select>
        </div>
        <div className="space-y-1">
          <p className="text-xs font-medium text-muted-foreground">
            {t('spend.filter.scopeKind')}
          </p>
          <Select
            value={scopeKind}
            onValueChange={(v) =>
              setScopeKind(v as ScopeKind | typeof ALL_SCOPES)
            }
          >
            <SelectTrigger className="w-36">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={ALL_SCOPES}>{t('spend.filter.allScopes')}</SelectItem>
              <SelectItem value="key">key</SelectItem>
              <SelectItem value="model">model</SelectItem>
              <SelectItem value="provider">provider</SelectItem>
            </SelectContent>
          </Select>
        </div>
        <div className="space-y-1 flex-1 min-w-[200px]">
          <p className="text-xs font-medium text-muted-foreground">
            {t('spend.filter.scopeId')}
          </p>
          <Input
            placeholder={t('spend.filter.scopeIdPlaceholder')}
            value={scopeId}
            onChange={(e) => setScopeId(e.target.value)}
          />
        </div>
      </div>

      {data?.cluster?.enabled && (
        <div className="border-b bg-card/40 px-6 py-2 text-xs text-muted-foreground">
          {t('spend.cluster.banner', {
            count: data.cluster.peer_count,
          })}
        </div>
      )}

      <div className="grid grid-cols-2 gap-3 border-b px-6 py-4 md:grid-cols-4">
        <StatTile
          label={t('spend.totals.cost')}
          value={`$${totals.cost.toFixed(2)}`}
        />
        <StatTile
          label={t('spend.totals.requests')}
          value={totals.requests.toLocaleString()}
        />
        <StatTile
          label={t('spend.totals.input')}
          value={totals.input.toLocaleString()}
        />
        <StatTile
          label={t('spend.totals.output')}
          value={totals.output.toLocaleString()}
        />
      </div>

      <div className="flex-1 overflow-auto p-6">
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">{t('spend.loadError')}</p>
        ) : (data?.list ?? []).length === 0 ? (
          <p className="text-sm text-muted-foreground">{t('spend.empty')}</p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('spend.col.period')}</th>
                <th className="px-3 py-2 font-medium">{t('spend.col.scope')}</th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('spend.col.requests')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('spend.col.input')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('spend.col.output')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('spend.col.cost')}
                </th>
              </tr>
            </thead>
            <tbody>
              {(data?.list ?? []).map((r, i) => (
                <tr key={i} className="border-b hover:bg-muted/40">
                  <td className="py-2 font-mono text-xs">{r.period_label}</td>
                  <td className="px-3 py-2 text-xs">
                    <Badge variant="secondary">{r.scope_kind}</Badge>
                    <span className="ml-2 font-mono text-muted-foreground">
                      {r.scope_id}
                    </span>
                  </td>
                  <td className="px-3 py-2 text-right font-mono">
                    {r.requests.toLocaleString()}
                  </td>
                  <td className="px-3 py-2 text-right font-mono">
                    {r.input_tokens.toLocaleString()}
                  </td>
                  <td className="px-3 py-2 text-right font-mono">
                    {r.output_tokens.toLocaleString()}
                  </td>
                  <td className="px-3 py-2 text-right font-mono">
                    ${r.cost_usd.toFixed(4)}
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

function StatTile({ label, value }: { label: string; value: string }) {
  return (
    <div className="rounded-lg border bg-card px-4 py-3">
      <p className="text-xs text-muted-foreground">{label}</p>
      <p className="mt-1 text-xl font-semibold tabular-nums">{value}</p>
    </div>
  );
}
