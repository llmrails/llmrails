import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import { BookOpen, Pencil, Plus, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { useDeletePrompt, usePrompts } from '@/lib/queries/prompts';

export const Route = createFileRoute('/_layout/prompt-repo/')({
  component: PromptListPage,
});

function PromptListPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data, isLoading, isError } = usePrompts();
  const del = useDeletePrompt();

  const rows = (data?.list ?? []).map((entry) => ({
    id: entry.key.replace('/prompts/', ''),
    ...entry.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <BookOpen className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('prompts.title')}</h1>
        </div>
        <Button asChild size="lg" className="ml-auto">
          <Link to="/prompt-repo/create">
            <Plus className="mr-1.5 h-4 w-4" />
            {t('prompts.add')}
          </Link>
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6">
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">{t('prompts.loadError')}</p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('prompts.empty')}{' '}
            <Link to="/prompt-repo/create" className="underline underline-offset-2">
              {t('prompts.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('prompts.col.name')}</th>
                <th className="px-3 py-2 font-medium">
                  {t('prompts.col.description')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('prompts.col.tags')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('prompts.col.variables')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id} className="border-b align-top hover:bg-muted/40">
                  <td className="py-2 font-medium">{r.name}</td>
                  <td className="px-3 py-2 text-xs text-muted-foreground">
                    {r.description ?? '—'}
                  </td>
                  <td className="px-3 py-2">
                    <div className="flex flex-wrap gap-1">
                      {(r.tags ?? []).map((t) => (
                        <Badge
                          key={t}
                          variant="secondary"
                          className="text-[10px]"
                        >
                          {t}
                        </Badge>
                      ))}
                    </div>
                  </td>
                  <td className="px-3 py-2">
                    <Badge variant="outline">{r.variables?.length ?? 0}</Badge>
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      onClick={() =>
                        navigate({
                          to: '/prompt-repo/$id',
                          params: { id: r.id },
                        })
                      }
                    >
                      <Pencil />
                    </Button>
                    <Button
                      variant="destructive"
                      size="icon-lg"
                      onClick={() => del.mutate(r.id)}
                    >
                      <Trash2 />
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}
