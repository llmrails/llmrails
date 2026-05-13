import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';

import { FormShell } from '@/components/governance/form-shell';
import { TeamForm } from '@/components/governance/team-form';
import type { Team } from '@/lib/api/types';
import { teamsQ } from '@/lib/queries/governance';

export const Route = createFileRoute('/_layout/governance/teams/create')({
  component: TeamCreatePage,
});

function TeamCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = teamsQ.useCreate();

  async function handleSubmit(value: Team) {
    await create.mutateAsync(value);
    navigate({ to: '/governance/teams' });
  }

  return (
    <FormShell
      title={t('teams.title')}
      heading={t('teams.createTitle')}
      onClose={() => navigate({ to: '/governance/teams' })}
    >
      <TeamForm
        onSubmit={handleSubmit}
        onCancel={() => navigate({ to: '/governance/teams' })}
        submitLabel={t('teams.createBtn')}
        isPending={create.isPending}
        error={create.error?.message}
      />
    </FormShell>
  );
}
