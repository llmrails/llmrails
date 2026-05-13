import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import { Pencil, Plus, Trash2, Wrench } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
  useDeleteMcpToolGroup,
  useMcpServers,
  useMcpToolGroups,
} from '@/lib/queries/mcp';

export const Route = createFileRoute('/_layout/mcp/tool-groups/')({
  component: McpToolGroupsPage,
});

function McpToolGroupsPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data, isLoading, isError } = useMcpToolGroups();
  const servers = useMcpServers();
  const del = useDeleteMcpToolGroup();

  const serverNameById = new Map<string, string>(
    (servers.data?.list ?? []).map((entry) => [
      entry.key.replace('/mcp-servers/', ''),
      entry.value.name,
    ]),
  );

  const rows = (data?.list ?? []).map((entry) => ({
    id: entry.key.replace('/mcp-tool-groups/', ''),
    ...entry.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Wrench className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">
            {t('mcp.toolGroups.title')}
          </h1>
        </div>
        <Button asChild size="lg" className="ml-auto">
          <Link to="/mcp/tool-groups/create">
            <Plus className="mr-1.5 h-4 w-4" />
            {t('mcp.toolGroups.add')}
          </Link>
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6 space-y-3">
        <p className="text-sm text-muted-foreground">
          {t('mcp.toolGroups.intro')}
        </p>
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">
            {t('mcp.toolGroups.loadError')}
          </p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('mcp.toolGroups.empty')}{' '}
            <Link
              to="/mcp/tool-groups/create"
              className="underline underline-offset-2"
            >
              {t('mcp.toolGroups.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('mcp.toolGroups.col.name')}</th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.toolGroups.col.servers')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('mcp.toolGroups.col.status')}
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
                    <div className="flex flex-wrap gap-1">
                      {r.servers.map((s, i) => (
                        <Badge
                          key={`${r.id}-${s.server_id}-${i}`}
                          variant="secondary"
                          className="font-mono text-[10px]"
                        >
                          {serverNameById.get(s.server_id) ?? s.server_id.slice(0, 8) + '…'}
                          {s.allowed_tools && s.allowed_tools.length
                            ? ` (${s.allowed_tools.length})`
                            : ' (all)'}
                        </Badge>
                      ))}
                    </div>
                  </td>
                  <td className="px-3 py-2">
                    {r.enabled === false ? (
                      <Badge variant="outline">
                        {t('mcp.toolGroups.status.disabled')}
                      </Badge>
                    ) : (
                      <Badge variant="secondary">
                        {t('mcp.toolGroups.status.enabled')}
                      </Badge>
                    )}
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      onClick={() =>
                        navigate({
                          to: '/mcp/tool-groups/$id',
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
