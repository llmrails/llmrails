import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Button } from '@/components/ui/button';
import { WebhookForm } from '@/components/webhooks/webhook-form';
import type { Webhook } from '@/lib/api/types';
import { useCreateWebhook } from '@/lib/queries/webhooks';

export const Route = createFileRoute('/_layout/webhooks/create')({
  component: WebhookCreatePage,
});

function WebhookCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = useCreateWebhook();

  async function handleSubmit(value: Webhook) {
    await create.mutateAsync(value);
    navigate({ to: '/webhooks' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('webhooks.title')}</h1>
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
          <h2 className="text-base font-semibold">{t('webhooks.createTitle')}</h2>
          <WebhookForm
            onSubmit={handleSubmit}
            onCancel={() => navigate({ to: '/webhooks' })}
            submitLabel={t('webhooks.createBtn')}
            isPending={create.isPending}
            error={create.error?.message}
          />
        </div>
      </div>
    </div>
  );
}
