import { Link, createFileRoute, useNavigate } from '@tanstack/react-router';
import { DollarSign, Pencil, Plus, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { useBudgets, useDeleteBudget } from '@/lib/queries/budgets';

export const Route = createFileRoute('/_layout/budgets/')({
  component: BudgetsListPage,
});

function BudgetsListPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { data, isLoading, isError } = useBudgets();
  const del = useDeleteBudget();

  const rows = (data?.list ?? []).map((e) => ({
    id: e.key.replace('/budgets/', ''),
    ...e.value,
  }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <DollarSign className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{t('budgets.title')}</h1>
        </div>
        <Button asChild size="lg" className="ml-auto">
          <Link to="/budgets/create">
            <Plus className="mr-1.5 h-4 w-4" />
            {t('budgets.add')}
          </Link>
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto p-6">
        {isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : isError ? (
          <p className="text-sm text-destructive">{t('budgets.loadError')}</p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {t('budgets.empty')}{' '}
            <Link to="/budgets/create" className="underline underline-offset-2">
              {t('budgets.emptyAction')}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                <th className="py-2 font-medium">{t('budgets.col.name')}</th>
                <th className="px-3 py-2 font-medium">
                  {t('budgets.col.scope')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('budgets.col.period')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('budgets.col.limit')}
                </th>
                <th className="px-3 py-2 font-medium">
                  {t('budgets.col.action')}
                </th>
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id} className="border-b hover:bg-muted/40">
                  <td className="py-2 font-medium">{r.name}</td>
                  <td className="px-3 py-2 text-xs">
                    <Badge variant="secondary">{r.scope_kind}</Badge>
                    <span className="ml-2 font-mono text-muted-foreground">
                      {r.scope_id.slice(0, 12)}…
                    </span>
                  </td>
                  <td className="px-3 py-2">{r.period}</td>
                  <td className="px-3 py-2">${r.limit_usd.toFixed(2)}</td>
                  <td className="px-3 py-2">
                    <Badge
                      variant={r.action === 'block' ? 'destructive' : 'outline'}
                    >
                      {r.action}
                    </Badge>
                  </td>
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      onClick={() =>
                        navigate({ to: '/budgets/$id', params: { id: r.id } })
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
