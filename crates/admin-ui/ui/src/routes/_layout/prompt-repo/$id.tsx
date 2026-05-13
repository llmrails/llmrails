import { createFileRoute, useNavigate, useParams } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { PromptForm } from '@/components/prompts/prompt-form';
import { Button } from '@/components/ui/button';
import type { Prompt } from '@/lib/api/types';
import { usePrompt, useUpdatePrompt } from '@/lib/queries/prompts';

export const Route = createFileRoute('/_layout/prompt-repo/$id')({
  component: PromptEditPage,
});

function PromptEditPage() {
  const { t } = useTranslation();
  const { id } = useParams({ from: '/_layout/prompt-repo/$id' });
  const navigate = useNavigate();
  const { data, isLoading, isError } = usePrompt(id);
  const update = useUpdatePrompt(id);

  async function handleSubmit(value: Prompt) {
    await update.mutateAsync(value);
    navigate({ to: '/prompt-repo' });
  }

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <h1 className="flex-1 text-xl font-semibold">{t('prompts.editTitle')}</h1>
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
          {isLoading ? (
            <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
          ) : isError || !data ? (
            <p className="text-sm text-destructive">{t('prompts.loadError')}</p>
          ) : (
            <PromptForm
              initial={data.value}
              nameLocked
              onSubmit={handleSubmit}
              onCancel={() => navigate({ to: '/prompt-repo' })}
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
