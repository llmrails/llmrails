import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import { DollarSign, Pencil, Plus, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
  useDeletePricingOverride,
  usePricingOverrides,
} from '@/lib/queries/pricing';

export const Route = createFileRoute('/_layout/custom-pricing/')({
  component: CustomPricingPage,
});

const LITELLM_SRC =
  'https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json';

function CustomPricingPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data, isLoading, isError } = usePricingOverrides();
  const del = useDeletePricingOverride();

  const rows = (data?.list ?? []).map((entry) => ({
    id: entry.key.replace('/pricing/', ''),
    ...entry.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <DollarSign className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('pricing.title')}</h1>
        </div>
        <Button asChild size="lg" className="ml-auto">
          <Link to="/custom-pricing/create">
            <Plus className="mr-1.5 h-4 w-4" />
            {t('pricing.add')}
          </Link>
        </Button>
      </PageHeader>

      <div className="flex-1 overflow-auto p-6 space-y-4">
        <section className="rounded-xl border bg-card p-4 text-sm text-muted-foreground">
          {t('pricing.intro')}{' '}
          <a
            href={LITELLM_SRC}
            target="_blank"
            rel="noreferrer"
            className="font-mono text-xs underline underline-offset-2"
          >
            LiteLLM table
          </a>
          .
        </section>

        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">{t('pricing.loadError')}</p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('pricing.empty')}{' '}
            <Link to="/custom-pricing/create" className="underline underline-offset-2">
              {t('pricing.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('pricing.col.model')}</th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('pricing.col.input')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('pricing.col.output')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('pricing.col.cache')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('pricing.col.description')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id} className="border-b hover:bg-muted/40">
                  <td className="py-2 font-mono text-xs">{r.model}</td>
                  <td className="px-3 py-2 text-right font-mono">
                    ${r.input_per_1m_usd.toFixed(3)}/M
                  </td>
                  <td className="px-3 py-2 text-right font-mono">
                    ${r.output_per_1m_usd.toFixed(3)}/M
                  </td>
                  <td className="px-3 py-2 text-xs">
                    {r.cache_read_per_1m_usd != null ||
                    r.cache_write_per_1m_usd != null ? (
                      <Badge variant="secondary" className="text-[10px]">
                        cache
                      </Badge>
                    ) : (
                      <span className="text-muted-foreground">—</span>
                    )}
                  </td>
                  <td className="px-3 py-2 text-xs text-muted-foreground">
                    {r.description ?? '—'}
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      onClick={() =>
                        navigate({
                          to: '/custom-pricing/$id',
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
