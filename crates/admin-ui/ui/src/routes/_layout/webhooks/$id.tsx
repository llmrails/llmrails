import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Button } from '@/components/ui/button';
import { WebhookForm } from '@/components/webhooks/webhook-form';
import type { Webhook } from '@/lib/api/types';
import { useUpdateWebhook, useWebhook } from '@/lib/queries/webhooks';

export const Route = createFileRoute('/_layout/webhooks/$id')({
  component: WebhookEditPage,
});

function WebhookEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/webhooks/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = useWebhook(id);
  const update = useUpdateWebhook(id);

  async function handleSubmit(value: Webhook) {
    await update.mutateAsync(value);
    navigate({ to: '/webhooks' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('webhooks.editTitle')}</h1>
        <Button
          variant="ghost"
          size="icon"
          onClick={() => navigate({ to: '/webhooks' })}
          aria-label={t('common.close')}
        >
          <X className="h-5 w-5" />
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto bg-muted/20 p-5">
        <div className="mx-auto max-w-3xl space-y-6">
          {isLoading ? (
            <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
          ) : isError || !data ? (
            <p className="text-sm text-destructive">{t('webhooks.loadError')}</p>
          ) : (
            <WebhookForm
              initial={data.value}
              onSubmit={handleSubmit}
              onCancel={() => navigate({ to: '/webhooks' })}
              submitLabel={t('common.saveChanges')}
              isPending={update.isPending}
              error={update.error?.message}
            />
          )}
        </div>
      </div>
    </div>
  );
}
