import { createFileRoute } from '@tanstack/react-router';
import { Building2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { EntityListPage } from '@/components/governance/entity-list';
import { Badge } from '@/components/ui/badge';
import { businessUnitsQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/business-units/')({
  component: BusinessUnitsPage,
});

function BusinessUnitsPage() {
  const { t } = useTranslation();
  const query = businessUnitsQ.useList();
  const del = businessUnitsQ.useDelete();

  return (
    <EntityListPage
      icon={Building2}
      title={t('businessUnits.title')}
      addLabel={t('businessUnits.add')}
      loadError={t('businessUnits.loadError')}
      empty={t('businessUnits.empty')}
      emptyAction={t('businessUnits.emptyAction')}
      basePath="/governance/business-units"
      keyPrefix="/business_units/"
      query={query}
      onDelete={(id) => del.mutate(id)}
      columns={[
        {
          header: t('businessUnits.col.name'),
          cell: (bu) => bu.name,
          className: 'py-2 font-medium',
        },
        {
          header: t('businessUnits.col.customerCount'),
          cell: (bu) => (
            <Badge variant="secondary">
              {bu.customer_ids?.length ?? 0}
            </Badge>
          ),
        },
      ]}
    />
  );
}
