import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { PricingForm } from '@/components/pricing/pricing-form';
import { Button } from '@/components/ui/button';
import type { PricingOverride } from '@/lib/api/types';
import {
  usePricingOverride,
  useUpdatePricingOverride,
} from '@/lib/queries/pricing';

export const Route = createFileRoute('/_layout/custom-pricing/$id')({
  component: PricingEditPage,
});

function PricingEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/custom-pricing/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = usePricingOverride(id);
  const update = useUpdatePricingOverride(id);

  async function handleSubmit(value: PricingOverride) {
    await update.mutateAsync(value);
    navigate({ to: '/custom-pricing' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('pricing.editTitle')}</h1>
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
          {isLoading ? (
            <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
          ) : isError || !data ? (
            <p className="text-sm text-destructive">{t('pricing.loadError')}</p>
          ) : (
            <PricingForm
              initial={data.value}
              modelLocked
              onSubmit={handleSubmit}
              onCancel={() => navigate({ to: '/custom-pricing' })}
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
