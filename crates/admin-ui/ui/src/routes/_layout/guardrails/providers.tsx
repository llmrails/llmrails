import { Link, createFileRoute } from '@tanstack/react-router';
import { CheckCircle2, Server, XCircle } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { useProviders } from '@/lib/queries/providers';

export const Route = createFileRoute('/_layout/guardrails/providers')({
  component: GuardrailsProvidersPage,
});

const MODERATION_CAPABLE = new Set([
  'openai',
  'azure',
  'openrouter',
  'groq',
  'fireworks-ai',
  'mistral',
]);

function GuardrailsProvidersPage() {
  const { t } = useTranslation();
  const { data, isLoading } = useProviders();

  const rows = (data?.list ?? []).map((entry) => ({
    id: entry.key.replace('/providers/', ''),
    ...entry.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Server className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">
            {t('guardrailsProviders.title')}
          </h1>
        </div>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6">
        <p className="mb-4 text-sm text-muted-foreground">
          {t('guardrailsProviders.intro')}
        </p>
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('guardrailsProviders.empty')}{' '}
            <Link to="/providers" className="underline underline-offset-2">
              {t('guardrailsProviders.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">
                  {t('guardrailsProviders.col.name')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('guardrailsProviders.col.type')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('guardrailsProviders.col.moderation')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('guardrailsProviders.col.usage')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((p) => {
                const capable = MODERATION_CAPABLE.has(p.type);
                return (
                  <tr key={p.id} className="border-b hover:bg-muted/40">
                    <td className="py-2 font-medium">{p.name}</td>
                    <td className="px-3 py-2">
                      <Badge variant="secondary">{p.type}</Badge>
                    </td>
                    <td className="px-3 py-2">
                      {capable ? (
                        <span className="inline-flex items-center gap-1 text-xs text-emerald-600 dark:text-emerald-400">
                          <CheckCircle2 className="h-3.5 w-3.5" />
                          {t('guardrailsProviders.supported')}
                        </span>
                      ) : (
                        <span className="inline-flex items-center gap-1 text-xs text-muted-foreground">
                          <XCircle className="h-3.5 w-3.5" />
                          {t('guardrailsProviders.notSupported')}
                        </span>
                      )}
                    </td>
                    <td className="px-3 py-2 text-xs text-muted-foreground">
                      {capable
                        ? t('guardrailsProviders.usageHint', { id: p.id })
                        : '—'}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}
