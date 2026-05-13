import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { PricingForm } from '@/components/pricing/pricing-form';
import { Button } from '@/components/ui/button';
import type { PricingOverride } from '@/lib/api/types';
import { useCreatePricingOverride } from '@/lib/queries/pricing';

export const Route = createFileRoute('/_layout/custom-pricing/create')({
  component: PricingCreatePage,
});

function PricingCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = useCreatePricingOverride();

  async function handleSubmit(value: PricingOverride) {
    await create.mutateAsync(value);
    navigate({ to: '/custom-pricing' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('pricing.title')}</h1>
        <Button
          variant="ghost"
          size="icon"
          onClick={() => navigate({ to: '/custom-pricing' })}
          aria-label={t('common.close')}
        >
          <X className="h-5 w-5" />
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto bg-muted/20 p-5">
        <div className="mx-auto max-w-3xl space-y-6">
          <h2 className="text-base font-semibold">{t('pricing.createTitle')}</h2>
          <PricingForm
            onSubmit={handleSubmit}
            onCancel={() => navigate({ to: '/custom-pricing' })}
            submitLabel={t('pricing.createBtn')}
            isPending={create.isPending}
            error={create.error?.message}
          />
        </div>
      </div>
    </div>
  );
}
