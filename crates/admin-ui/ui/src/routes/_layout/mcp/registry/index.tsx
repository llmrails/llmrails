import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import {
  AlertTriangle,
  CheckCircle2,
  Database,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
  useDeleteMcpServer,
  useMcpServers,
  useProbeMcpServer,
} from '@/lib/queries/mcp';

export const Route = createFileRoute('/_layout/mcp/registry/')({
  component: McpRegistryPage,
});

function McpRegistryPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data, isLoading, isError } = useMcpServers();
  const del = useDeleteMcpServer();
  const probe = useProbeMcpServer();

  const rows = (data?.list ?? []).map((entry) => ({
    id: entry.key.replace('/mcp-servers/', ''),
    ...entry.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Database className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('mcp.registry.title')}</h1>
        </div>
        <Button asChild size="lg" className="ml-auto">
          <Link to="/mcp/registry/create">
            <Plus className="mr-1.5 h-4 w-4" />
            {t('mcp.registry.add')}
          </Link>
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6 space-y-3">
        <p className="text-sm text-muted-foreground">
          {t('mcp.registry.intro')}
        </p>
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">
            {t('mcp.registry.loadError')}
          </p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('mcp.registry.empty')}{' '}
            <Link to="/mcp/registry/create" className="underline underline-offset-2">
              {t('mcp.registry.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">
                  {t('mcp.registry.col.name')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.registry.col.transport')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.registry.col.url')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.registry.col.status')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id} className="border-b align-top hover:bg-muted/40">
                  <td className="py-2 font-medium">
                    {r.name}
                    {r.description && (
                      <p className="mt-0.5 text-xs text-muted-foreground">
                        {r.description}
                      </p>
                    )}
                  </td>
                  <td className="px-3 py-2">
                    <Badge variant="secondary" className="font-mono text-[10px]">
                      {r.transport}
                    </Badge>
                  </td>
                  <td className="px-3 py-2 font-mono text-xs text-muted-foreground">
                    {r.url}
                  </td>
                  <td className="px-3 py-2">
                    {r.enabled === false ? (
                      <Badge variant="outline">
                        {t('mcp.registry.status.disabled')}
                      </Badge>
                    ) : (
                      <Badge variant="secondary">
                        {t('mcp.registry.status.enabled')}
                      </Badge>
                    )}
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      title={t('mcp.registry.probe')}
                      onClick={() => probe.mutate(r.id)}
                      disabled={probe.isPending}
                    >
                      <RefreshCw />
                    </Button>
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      onClick={() =>
                        navigate({
                          to: '/mcp/registry/$id',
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
        {probe.data && (
          <div className="rounded-xl border bg-card p-4">
            <p className="text-xs text-muted-foreground">
              {t('mcp.registry.lastProbe', {
                count: probe.data.tools_count,
                id: probe.data.server_id,
              })}
            </p>
            {probe.data.last_error ? (
              <p className="mt-1 inline-flex items-center gap-1 text-xs text-destructive">
                <AlertTriangle className="h-3.5 w-3.5" />
                {probe.data.last_error}
              </p>
            ) : (
              <p className="mt-1 inline-flex items-center gap-1 text-xs text-emerald-600 dark:text-emerald-400">
                <CheckCircle2 className="h-3.5 w-3.5" />
                {t('mcp.registry.probeOk')}
              </p>
            )}
            {probe.data.tools.length > 0 && (
              <div className="mt-2 flex flex-wrap gap-1">
                {probe.data.tools.slice(0, 12).map((tool) => (
                  <Badge
                    key={tool.name}
                    variant="outline"
                    className="font-mono text-[10px]"
                  >
                    {tool.name}
                  </Badge>
                ))}
                {probe.data.tools.length > 12 && (
                  <span className="text-xs text-muted-foreground">
                    +{probe.data.tools.length - 12}
                  </span>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
