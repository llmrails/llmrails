import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { FormShell } from '@/components/governance/form-shell';
import { TeamForm } from '@/components/governance/team-form';
import type { Team } from '@/lib/api/types';
import { teamsQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/teams/$id')({
  component: TeamEditPage,
});

function TeamEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/governance/teams/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = teamsQ.useOne(id);
  const update = teamsQ.useUpdate(id);

  async function handleSubmit(value: Team) {
    await update.mutateAsync(value);
    navigate({ to: '/governance/teams' });
  }

  return (
    <FormShell
      title={t('teams.editTitle')}
      heading={t('teams.editTitle')}
      onClose={() => navigate({ to: '/governance/teams' })}
    >
      {isLoading ? (
        <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
      ) : isError || !data ? (
        <p className="text-sm text-destructive">{t('teams.loadError')}</p>
      ) : (
        <TeamForm
          initial={data.value}
          nameLocked
          onSubmit={handleSubmit}
          onCancel={() => navigate({ to: '/governance/teams' })}
          submitLabel={t('common.saveChanges')}
          isPending={update.isPending}
          error={update.error?.message}
        />
      )}
    </FormShell>
  );
}
