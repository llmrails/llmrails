import { createFileRoute } from '@tanstack/react-router';
import { FileText } from 'lucide-react';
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

export const Route = createFileRoute('/_layout/settings/logging')({
  component: LoggingPage,
});

function LoggingPage() {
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
          {t('settingsLogging.loadError')}
        </p>
      </ShellHeader>
    );
  }

  const dirty =
    draft.logging.ring_capacity !== data.logging.ring_capacity ||
    draft.logging.sample_rate !== data.logging.sample_rate ||
    draft.logging.audit_ring_capacity !== data.logging.audit_ring_capacity;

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
          {t('settingsLogging.intro')}
        </p>

        <Section
          title={t('settingsLogging.ring.title')}
          badge={<Badge variant="outline">{t('settingsLogging.hotReload')}</Badge>}
        >
          <NumberField
            label={t('settingsLogging.fields.ringCapacity')}
            hint={t('settingsLogging.fields.ringCapacityHint')}
            value={draft.logging.ring_capacity}
            onChange={(v) =>
              setDraft({
                ...draft,
                logging: { ...draft.logging, ring_capacity: v },
              })
            }
            min={100}
            max={1000000}
            step={100}
          />
          <NumberField
            label={t('settingsLogging.fields.sampleRate')}
            hint={t('settingsLogging.fields.sampleRateHint')}
            value={draft.logging.sample_rate}
            onChange={(v) =>
              setDraft({
                ...draft,
                logging: {
                  ...draft.logging,
                  sample_rate: Math.max(0, Math.min(1, v)),
                },
              })
            }
            min={0}
            max={1}
            step={0.05}
          />
          <NumberField
            label={t('settingsLogging.fields.auditRingCapacity')}
            hint={t('settingsLogging.fields.auditRingCapacityHint')}
            value={draft.logging.audit_ring_capacity}
            onChange={(v) =>
              setDraft({
                ...draft,
                logging: { ...draft.logging, audit_ring_capacity: v },
              })
            }
            min={100}
            max={100000}
            step={100}
          />
        </Section>

        <Section
          title={t('settingsLogging.shipping.title')}
          badge={<Badge variant="outline">{t('settingsLogging.readOnly')}</Badge>}
        >
          <ReadOnlyRow
            label="log target"
            value="llmrails::events (info)"
            hint={t('settingsLogging.shipping.logSinkHint')}
          />
          <ReadOnlyRow
            label="OTLP logs"
            value="via opentelemetry-otlp"
            hint={t('settingsLogging.shipping.otlpHint')}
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
          <FileText className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('settingsLogging.title')}</h1>
        </div>
      </PageHeader>
      {children}
    </div>
  );
}
