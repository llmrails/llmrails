import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, pricingApi } from '@/lib/api/client';
import type { PricingOverride } from '@/lib/api/types';

const KEY = 'pricing-overrides';

export function usePricingOverrides() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'list'] as const,
    queryFn: () => pricingApi.list(key!),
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

export function usePricingOverride(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'detail', id] as const,
    queryFn: () => pricingApi.get(key!, id),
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

export function useCreatePricingOverride() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: PricingOverride) => pricingApi.create(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useUpdatePricingOverride(id: string) {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: PricingOverride) => pricingApi.update(key!, id, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useDeletePricingOverride() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => pricingApi.delete(key!, id),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}
