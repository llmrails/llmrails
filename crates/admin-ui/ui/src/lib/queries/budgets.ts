import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, budgetsApi } from '@/lib/api/client';
import type { Budget } from '@/lib/api/types';

export const budgetKeys = {
  all: ['budgets'] as const,
  list: () => [...budgetKeys.all, 'list'] as const,
  detail: (id: string) => [...budgetKeys.all, 'detail', id] as const,
};

export function useBudgets() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: budgetKeys.list(),
    queryFn: () => budgetsApi.list(key!),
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

export function useBudget(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: budgetKeys.detail(id),
    queryFn: () => budgetsApi.get(key!, id),
    enabled: !!key && !!id,
    retry: (count, err) => {
      if (err instanceof ApiClientError && err.status === 401) {
        openModal();
        return false;
      }
      return count < 2;
    },
  });
}

export function useCreateBudget() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Budget) => budgetsApi.create(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: budgetKeys.list() }),
  });
}

export function useUpdateBudget(id: string) {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Budget) => budgetsApi.update(key!, id, data),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: budgetKeys.list() });
      qc.invalidateQueries({ queryKey: budgetKeys.detail(id) });
    },
  });
}

export function useDeleteBudget() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => budgetsApi.delete(key!, id),
    onSuccess: () => qc.invalidateQueries({ queryKey: budgetKeys.list() }),
  });
}
