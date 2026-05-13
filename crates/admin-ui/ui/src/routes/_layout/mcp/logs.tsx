import { createFileRoute } from '@tanstack/react-router';
import { CheckCircle2, MessageSquare, RefreshCw, XCircle } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { useMcpActivity, useMcpStats, useProbeMcpServer } from '@/lib/queries/mcp';

export const Route = createFileRoute('/_layout/mcp/logs')({
  component: McpLogsPage,
});

function McpLogsPage() {
  const { t } = useTranslation();
  const { data, isLoading, isError, refetch } = useMcpStats(3000);
  const activity = useMcpActivity(100, 3000);
  const probe = useProbeMcpServer();

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <MessageSquare className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('mcp.logs.title')}</h1>
        </div>
        <Button
          variant="outline"
          size="sm"
          className="ml-auto"
          onClick={() => {
            refetch();
            activity.refetch();
          }}
        >
          {t('common.refresh')}
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto p-6 space-y-6">
        <p className="text-sm text-muted-foreground">{t('mcp.logs.intro')}</p>
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError || !data ? (
          <p className="text-sm text-destructive">{t('mcp.logs.loadError')}</p>
        ) : data.servers.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t('mcp.logs.empty')}</p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('mcp.logs.col.server')}</th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.logs.col.state')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.logs.col.tools')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.logs.col.lastRefresh')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.logs.col.error')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {data.servers.map((row) => (
                <tr key={row.server_id} className="border-b align-top hover:bg-muted/40">
                  <td className="py-2 font-medium">
                    {row.server_name}
                    <p className="mt-0.5 font-mono text-[10px] text-muted-foreground">
                      {row.url}
                    </p>
                  </td>
                  <td className="px-3 py-2">
                    {!row.enabled ? (
                      <Badge variant="outline">
                        {t('mcp.logs.state.disabled')}
                      </Badge>
                    ) : row.last_error ? (
                      <span className="inline-flex items-center gap-1 text-xs text-red-600 dark:text-red-400">
                        <XCircle className="h-3.5 w-3.5" />
                        {t('mcp.logs.state.error')}
                      </span>
                    ) : row.last_refresh_unix === 0 ? (
                      <Badge variant="secondary">
                        {t('mcp.logs.state.pending')}
                      </Badge>
                    ) : (
                      <span className="inline-flex items-center gap-1 text-xs text-emerald-600 dark:text-emerald-400">
                        <CheckCircle2 className="h-3.5 w-3.5" />
                        {t('mcp.logs.state.ok')}
                      </span>
                    )}
                  </td>
                  <td className="px-3 py-2 font-mono text-xs">
                    {row.tools_count}
                  </td>
                  <td className="px-3 py-2 font-mono text-xs">
                    {row.last_refresh_unix === 0
                      ? '—'
                      : formatAge(row.last_refresh_unix)}
                  </td>
                  <td className="px-3 py-2 font-mono text-[10px] text-red-600 dark:text-red-400 max-w-md truncate">
                    {row.last_error ?? '—'}
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={!row.enabled || probe.isPending}
                      onClick={() => probe.mutate(row.server_id)}
                    >
                      <RefreshCw className="mr-1.5 h-3.5 w-3.5" />
                      {t('mcp.logs.reprobe')}
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}

        <section className="space-y-3">
          <div>
            <h2 className="text-base font-semibold">
              {t('mcp.logs.activity.title')}
            </h2>
            <p className="mt-1 text-xs text-muted-foreground">
              {t('mcp.logs.activity.intro')}
            </p>
          </div>
          {activity.isLoading ? (
            <p className="text-sm text-muted-foreground">
              {t('common.loading')}
            </p>
          ) : activity.isError ? (
            <p className="text-sm text-destructive">
              {t('mcp.logs.activity.loadError')}
            </p>
          ) : activity.data?.events.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              {t('mcp.logs.activity.empty')}
            </p>
          ) : (
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                  <th className="py-2 font-medium">
                    {t('mcp.logs.activity.col.when')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('mcp.logs.activity.col.server')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('mcp.logs.activity.col.tool')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('mcp.logs.activity.col.source')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('mcp.logs.activity.col.duration')}
                  </th>
                  <th className="px-3 py-2 font-medium">
                    {t('mcp.logs.activity.col.outcome')}
                  </th>
                </tr>
              </thead>
              <tbody>
                {(activity.data?.events ?? []).map((ev, i) => (
                  <tr
                    key={`${ev.unix_secs}-${ev.server_id}-${ev.tool_name}-${i}`}
                    className="border-b align-top hover:bg-muted/40"
                  >
                    <td className="py-2 font-mono text-xs">
                      {formatAge(ev.unix_secs)}
                    </td>
                    <td className="px-3 py-2">{ev.server_name}</td>
                    <td className="px-3 py-2 font-mono text-xs">
                      {ev.tool_name}
                    </td>
                    <td className="px-3 py-2">
                      <Badge variant="outline" className="text-[10px]">
                        {ev.source}
                      </Badge>
                    </td>
                    <td className="px-3 py-2 font-mono text-xs">
                      {ev.duration_ms}ms
                    </td>
                    <td className="px-3 py-2">
                      {ev.is_error ? (
                        <span
                          className="inline-flex items-center gap-1 text-xs text-red-600 dark:text-red-400"
                          title={ev.error_msg ?? undefined}
                        >
                          <XCircle className="h-3.5 w-3.5" />
                          {ev.error_msg
                            ? ev.error_msg.length > 60
                              ? ev.error_msg.slice(0, 60) + '…'
                              : ev.error_msg
                            : t('mcp.logs.activity.outcome.error')}
                        </span>
                      ) : (
                        <span className="inline-flex items-center gap-1 text-xs text-emerald-600 dark:text-emerald-400">
                          <CheckCircle2 className="h-3.5 w-3.5" />
                          {t('mcp.logs.activity.outcome.ok')}
                        </span>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </section>
      </div>
    </div>
  );
}

function formatAge(unixSecs: number): string {
  const now = Math.floor(Date.now() / 1000);
  const delta = Math.max(0, now - unixSecs);
  if (delta < 60) return `${delta}s ago`;
  if (delta < 3600) return `${Math.floor(delta / 60)}m ago`;
  if (delta < 86400) return `${Math.floor(delta / 3600)}h ago`;
  return `${Math.floor(delta / 86400)}d ago`;
}
