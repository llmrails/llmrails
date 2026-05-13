import { createFileRoute } from '@tanstack/react-router';
import { Activity } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import {
  NumberField,
  ReadOnlyRow,
  Section,
} from '@/components/settings/runtime-section';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
  useRuntimeSettings,
  useUpdateRuntimeSettings,
} from '@/lib/queries/settings';
import type { RuntimeSettings } from '@/lib/api/types';

export const Route = createFileRoute('/_layout/settings/performance')({
  component: PerformancePage,
});

function PerformancePage() {
  const { t } = useTranslation();
  const { data, isLoading, isError } = useRuntimeSettings();
  const update = useUpdateRuntimeSettings();
  const [draft, setDraft] = useState<RuntimeSettings | null>(null);

  useEffect(() => {
    if (data && !draft) setDraft(data);
  }, [data, draft]);

  if (isLoading) {
    return (
      <ShellHeader t={t}>
        <p className="p-6 text-sm text-muted-foreground">
          {t('common.loading')}
        </p>
      </ShellHeader>
    );
  }
  if (isError || !data || !draft) {
    return (
      <ShellHeader t={t}>
        <p className="p-6 text-sm text-destructive">
          {t('settingsPerf.loadError')}
        </p>
      </ShellHeader>
    );
  }

  const ops = draft.operations;
  const orig = data.operations;
  const dirty =
    ops.webhook_max_retries !== orig.webhook_max_retries ||
    ops.webhook_backoff_max_secs !== orig.webhook_backoff_max_secs ||
    ops.health_probe_interval_secs !== orig.health_probe_interval_secs;

  async function save() {
    if (!draft) return;
    try {
      await update.mutateAsync(draft);
    } catch {
      /* surfaced via update.error below */
    }
  }
  function reset() {
    if (data) setDraft(data);
  }

  return (
    <ShellHeader t={t}>
      <div className="flex-1 overflow-auto p-6 space-y-6">
        <p className="text-sm text-muted-foreground">
          {t('settingsPerf.intro')}
        </p>

        <Section
          title={t('settingsPerf.ops.title')}
          badge={<Badge variant="outline">{t('settingsPerf.hotReload')}</Badge>}
        >
          <NumberField
            label={t('settingsPerf.fields.webhookMaxRetries')}
            hint={t('settingsPerf.fields.webhookMaxRetriesHint')}
            value={ops.webhook_max_retries}
            onChange={(v) =>
              setDraft({
                ...draft,
                operations: {
                  ...ops,
                  webhook_max_retries: Math.max(0, Math.min(10, v)),
                },
              })
            }
            min={0}
            max={10}
          />
          <NumberField
            label={t('settingsPerf.fields.webhookBackoffMaxSecs')}
            hint={t('settingsPerf.fields.webhookBackoffMaxSecsHint')}
            value={ops.webhook_backoff_max_secs}
            onChange={(v) =>
              setDraft({
                ...draft,
                operations: {
                  ...ops,
                  webhook_backoff_max_secs: Math.max(1, Math.min(3600, v)),
                },
              })
            }
            min={1}
            max={3600}
          />
          <NumberField
            label={t('settingsPerf.fields.healthProbeIntervalSecs')}
            hint={t('settingsPerf.fields.healthProbeIntervalSecsHint')}
            value={ops.health_probe_interval_secs}
            onChange={(v) =>
              setDraft({
                ...draft,
                operations: {
                  ...ops,
                  health_probe_interval_secs: Math.max(1, Math.min(3600, v)),
                },
              })
            }
            min={1}
            max={3600}
          />
        </Section>

        <Section
          title={t('settingsPerf.runtime.title')}
          badge={
            <Badge variant="outline">{t('settingsPerf.restartRequired')}</Badge>
          }
        >
          <ReadOnlyRow
            label="tokio runtime"
            value="multi-thread (TOKIO_WORKER_THREADS)"
            hint={t('settingsPerf.runtime.tokioHint')}
          />
          <ReadOnlyRow
            label="request body limit"
            value="2 MiB"
            hint={t('settingsPerf.runtime.bodyHint')}
          />
          <ReadOnlyRow
            label="event bus capacity"
            value="sized for 60s @ 10k rps"
            hint={t('settingsPerf.runtime.eventBusHint')}
          />
        </Section>

        {update.error && (
          <p className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive">
            {update.error.message}
          </p>
        )}

        <div className="sticky bottom-0 -mx-6 flex items-center justify-end gap-2 border-t bg-background px-6 py-3">
          <Button
            type="button"
            variant="outline"
            onClick={reset}
            disabled={!dirty || update.isPending}
          >
            {t('common.cancel')}
          </Button>
          <Button
            type="button"
            onClick={save}
            disabled={!dirty || update.isPending}
          >
            {update.isPending
              ? t('common.saving')
              : t('common.saveChanges')}
          </Button>
        </div>
      </div>
    </ShellHeader>
  );
}

function ShellHeader({
  t,
  children,
}: {
  t: (k: string) => string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Activity className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('settingsPerf.title')}</h1>
        </div>
      </PageHeader>
      {children}
    </div>
  );
}
