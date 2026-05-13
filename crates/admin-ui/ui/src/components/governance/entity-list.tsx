import { Link, useNavigate } from '@tanstack/react-router';
import { Pencil, Plus, Trash2, type LucideIcon } from 'lucide-react';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';

import { PageHeader } from '@/components/layout/page-header';
import { Button } from '@/components/ui/button';
import type { ItemResponse, ListResponse } from '@/lib/api/types';

export interface EntityColumn<T> {
  header: string;
  cell: (value: T, id: string) => ReactNode;
  className?: string;
}

export interface EntityListPageProps<T> {
  icon: LucideIcon;
  title: string;
  addLabel: string;
  loadError: string;
  empty: string;
  emptyAction: string;
  basePath: `/${string}`;
  keyPrefix: `/${string}/`;
  columns: EntityColumn<T>[];
  query: {
    data: ListResponse<T> | undefined;
    isLoading: boolean;
    isError: boolean;
  };
  onDelete: (id: string) => void;
}

export function EntityListPage<T>({
  icon: Icon,
  title,
  addLabel,
  loadError,
  empty,
  emptyAction,
  basePath,
  keyPrefix,
  columns,
  query,
  onDelete,
}: EntityListPageProps<T>) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const rows: Array<{ id: string; value: T; entry: ItemResponse<T> }> =
    (query.data?.list ?? []).map((entry) => ({
      id: entry.key.replace(keyPrefix, ''),
      value: entry.value,
      entry,
    }));

  return (
    <div className="flex h-full flex-col">
      <PageHeader>
        <div className="flex items-center gap-3">
          <Icon className="h-5 w-5 text-muted-foreground" />
          <h1 className="text-xl font-semibold">{title}</h1>
        </div>
        <Button asChild size="lg" className="ml-auto">
          <Link to={`${basePath}/create` as string}>
            <Plus className="mr-1.5 h-4 w-4" />
            {addLabel}
          </Link>
        </Button>
      </PageHeader>
      <div className="flex-1 overflow-auto p-6">
        {query.isLoading ? (
          <p className="text-sm text-muted-foreground">{t('common.loading')}</p>
        ) : query.isError ? (
          <p className="text-sm text-destructive">{loadError}</p>
        ) : rows.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {empty}{' '}
            <Link
              to={`${basePath}/create` as string}
              className="underline underline-offset-2"
            >
              {emptyAction}
            </Link>
          </p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wide text-muted-foreground">
                {columns.map((c, i) => (
                  <th key={i} className={c.className ?? 'px-3 py-2 font-medium'}>
                    {c.header}
                  </th>
                ))}
                <th className="px-3 py-2 text-right font-medium">
                  {t('common.action')}
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id} className="border-b hover:bg-muted/40">
                  {columns.map((c, i) => (
                    <td key={i} className={c.className ?? 'px-3 py-2'}>
                      {c.cell(r.value, r.id)}
                    </td>
                  ))}
                  <td className="px-3 py-2 text-right">
                    <Button
                      variant="ghost"
                      size="icon-lg"
                      onClick={() =>
                        navigate({
                          to: `${basePath}/$id` as string,
                          params: { id: r.id },
                        })
                      }
                    >
                      <Pencil />
                    </Button>
                    <Button
                      variant="destructive"
                      size="icon-lg"
                      onClick={() => onDelete(r.id)}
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
