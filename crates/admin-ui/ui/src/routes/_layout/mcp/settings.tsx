import { createFileRoute } from '@tanstack/react-router';
import { Settings } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Button } from '@/components/ui/button';
import { useMcpStats } from '@/lib/queries/mcp';

export const Route = createFileRoute('/_layout/mcp/settings')({
  component: McpSettingsPage,
});

function McpSettingsPage() {
  const { t } = useTranslation();
  const { data, isLoading, isError, refetch } = useMcpStats();

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Settings className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('mcp.settings.title')}</h1>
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
        <p className="text-sm text-muted-foreground">
          {t('mcp.settings.intro')}
        </p>
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError || !data ? (
          <p className="text-sm text-destructive">{t('mcp.settings.loadError')}</p>
        ) : (
          <>
            <section className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
              <Tile
                label={t('mcp.settings.tiles.serversTotal')}
                value={data.servers_total.toString()}
              />
              <Tile
                label={t('mcp.settings.tiles.serversEnabled')}
                value={data.servers_enabled.toString()}
                tone={data.servers_enabled > 0 ? 'good' : 'neutral'}
              />
              <Tile
                label={t('mcp.settings.tiles.serversDisabled')}
                value={data.servers_disabled.toString()}
              />
              <Tile
                label={t('mcp.settings.tiles.toolGroups')}
                value={data.tool_groups_total.toString()}
              />
              <Tile
                label={t('mcp.settings.tiles.toolsTotal')}
                value={data.tools_total.toString()}
              />
              <Tile
                label={t('mcp.settings.tiles.probesInError')}
                value={data.probes_in_error.toString()}
                tone={data.probes_in_error > 0 ? 'bad' : 'good'}
              />
            </section>

            <section className="rounded-xl border bg-card p-5">
              <h3 className="text-sm font-semibold">
                {t('mcp.settings.runtime.title')}
              </h3>
              <p className="mt-1 text-xs text-muted-foreground">
                {t('mcp.settings.runtime.hint')}
              </p>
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
  tone?: 'good' | 'neutral' | 'bad';
}

function Tile({ label, value, tone = 'neutral' }: TileProps) {
  return (
    <div className="rounded-xl border bg-card p-4">
      <p className="text-xs font-medium text-muted-foreground">{label}</p>
      <p
        className={`mt-2 text-xl font-semibold ${
          tone === 'good'
            ? 'text-emerald-600 dark:text-emerald-400'
            : tone === 'bad'
              ? 'text-red-600 dark:text-red-400'
              : ''
        }`}
      >
        {value}
      </p>
    </div>
  );
}
