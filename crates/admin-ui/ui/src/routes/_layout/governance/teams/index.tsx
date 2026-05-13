import { createFileRoute } from '@tanstack/react-router';
import { Users } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { EntityListPage } from '@/components/governance/entity-list';
import { Badge } from '@/components/ui/badge';
import { teamsQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/teams/')({
  component: TeamsPage,
});

function TeamsPage() {
  const { t } = useTranslation();
  const query = teamsQ.useList();
  const del = teamsQ.useDelete();

  return (
    <EntityListPage
      icon={Users}
      title={t('teams.title')}
      addLabel={t('teams.add')}
      loadError={t('teams.loadError')}
      empty={t('teams.empty')}
      emptyAction={t('teams.emptyAction')}
      basePath="/governance/teams"
      keyPrefix="/teams/"
      query={query}
      onDelete={(id) => del.mutate(id)}
      columns={[
        {
          header: t('teams.col.name'),
          cell: (team) => team.name,
          className: 'py-2 font-medium',
        },
        {
          header: t('teams.col.owner'),
          cell: (team) => (
            <span className="font-mono text-xs text-muted-foreground">
              {team.owner_user_id ?? '—'}
            </span>
          ),
        },
        {
          header: t('teams.col.memberCount'),
          cell: (team) => (
            <Badge variant="secondary">{team.members?.length ?? 0}</Badge>
          ),
        },
      ]}
    />
  );
}
