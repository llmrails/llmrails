import { createFileRoute } from '@tanstack/react-router';
import { Lock } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { EntityListPage } from '@/components/governance/entity-list';
import { Badge } from '@/components/ui/badge';
import { accessProfilesQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/access-profiles/')({
  component: AccessProfilesPage,
});

function AccessProfilesPage() {
  const { t } = useTranslation();
  const query = accessProfilesQ.useList();
  const del = accessProfilesQ.useDelete();

  return (
    <EntityListPage
      icon={Lock}
      title={t('accessProfiles.title')}
      addLabel={t('accessProfiles.add')}
      loadError={t('accessProfiles.loadError')}
      empty={t('accessProfiles.empty')}
      emptyAction={t('accessProfiles.emptyAction')}
      basePath="/governance/access-profiles"
      keyPrefix="/access_profiles/"
      query={query}
      onDelete={(id) => del.mutate(id)}
      columns={[
        {
          header: t('accessProfiles.col.name'),
          cell: (p) => p.name,
          className: 'py-2 font-medium',
        },
        {
          header: t('accessProfiles.col.permissions'),
          cell: (p) => (
            <div className="flex flex-wrap gap-1">
              {p.permissions.slice(0, 6).map((perm, i) => (
                <Badge key={i} variant="secondary" className="font-mono text-[10px]">
                  {perm.resource}:{perm.actions.join(',')}
                </Badge>
              ))}
              {p.permissions.length > 6 && (
                <span className="text-xs text-muted-foreground">
                  +{p.permissions.length - 6}
                </span>
              )}
            </div>
          ),
        },
      ]}
    />
  );
}
