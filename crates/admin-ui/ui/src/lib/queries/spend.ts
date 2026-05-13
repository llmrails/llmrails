import { useQuery } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, spendApi } from '@/lib/api/client';
import type { Period, ScopeKind } from '@/lib/api/types';

interface SpendFilter {
  period: Period;
  scope_kind?: ScopeKind;
  scope_id?: string;
}

export function useSpend(filter: SpendFilter) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: ['spend', filter] as const,
    queryFn: () =>
      spendApi.list(key!, filter.period, {
        scope_kind: filter.scope_kind,
        scope_id: filter.scope_id,
      }),
    enabled: !!key,
    retry: (count, err) => {
      if (err instanceof ApiClientError && err.status === 401) {
        openModal();
        return false;
      }
      return count < 2;
    },
  });
}
