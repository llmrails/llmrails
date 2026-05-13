import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { PromptForm } from '@/components/prompts/prompt-form';
import { Button } from '@/components/ui/button';
import type { Prompt } from '@/lib/api/types';
import { useCreatePrompt } from '@/lib/queries/prompts';

export const Route = createFileRoute('/_layout/prompt-repo/create')({
  component: PromptCreatePage,
});

function PromptCreatePage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const create = useCreatePrompt();

  async function handleSubmit(value: Prompt) {
    await create.mutateAsync(value);
    navigate({ to: '/prompt-repo' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('prompts.title')}</h1>
        <Button
          variant="ghost"
          size="icon"
          onClick={() => navigate({ to: '/prompt-repo' })}
          aria-label={t('common.close')}
        >
          <X className="h-5 w-5" />
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto bg-muted/20 p-5">
        <div className="mx-auto max-w-3xl space-y-6">
          <h2 className="text-base font-semibold">{t('prompts.createTitle')}</h2>
          <PromptForm
            onSubmit={handleSubmit}
            onCancel={() => navigate({ to: '/prompt-repo' })}
            submitLabel={t('prompts.createBtn')}
            isPending={create.isPending}
            error={create.error?.message}
          />
        </div>
      </div>
    </div>
  );
}
