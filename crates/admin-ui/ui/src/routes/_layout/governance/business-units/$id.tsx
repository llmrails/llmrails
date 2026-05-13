import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { BusinessUnitForm } from '@/components/governance/business-unit-form';
import { FormShell } from '@/components/governance/form-shell';
import type { BusinessUnit } from '@/lib/api/types';
import { businessUnitsQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/business-units/$id')({
  component: BusinessUnitEditPage,
});

function BusinessUnitEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/governance/business-units/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = businessUnitsQ.useOne(id);
  const update = businessUnitsQ.useUpdate(id);

  async function handleSubmit(value: BusinessUnit) {
    await update.mutateAsync(value);
    navigate({ to: '/governance/business-units' });
  }

  return (
    <FormShell
      title={t('businessUnits.editTitle')}
      heading={t('businessUnits.editTitle')}
      onClose={() => navigate({ to: '/governance/business-units' })}
    >
      {isLoading ? (
        <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
      ) : isError || !data ? (
        <p className="text-sm text-destructive">
          {t('businessUnits.loadError')}
        </p>
      ) : (
        <BusinessUnitForm
          initial={data.value}
          nameLocked
          onSubmit={handleSubmit}
          onCancel={() => navigate({ to: '/governance/business-units' })}
          submitLabel={t('common.saveChanges')}
          isPending={update.isPending}
          error={update.error?.message}
        />
      )}
    </FormShell>
  );
}
