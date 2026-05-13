import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { BusinessUnitForm } from '@/components/governance/business-unit-form';
import { FormShell } from '@/components/governance/form-shell';
import type { BusinessUnit } from '@/lib/api/types';
import { businessUnitsQ } from '@/lib/queries/governance';

export const Route = createFileRoute(
  '/_layout/governance/business-units/create',
)({
  component: BusinessUnitCreatePage,
});

function BusinessUnitCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = businessUnitsQ.useCreate();

  async function handleSubmit(value: BusinessUnit) {
    await create.mutateAsync(value);
    navigate({ to: '/governance/business-units' });
  }

  return (
    <FormShell
      title={t('businessUnits.title')}
      heading={t('businessUnits.createTitle')}
      onClose={() => navigate({ to: '/governance/business-units' })}
    >
      <BusinessUnitForm
        onSubmit={handleSubmit}
        onCancel={() => navigate({ to: '/governance/business-units' })}
        submitLabel={t('businessUnits.createBtn')}
        isPending={create.isPending}
        error={create.error?.message}
      />
    </FormShell>
  );
}
