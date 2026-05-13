import { useQuery } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, observabilityApi } from '@/lib/api/client';

export function useObservabilitySummary() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: ['observability-summary'] as const,
    queryFn: () => observabilityApi.summary(key!),
    enabled: !!key,
    refetchInterval: 5000,
    retry: (count, err) => {
      if (err instanceof ApiClientError && err.status === 401) {
        openModal();
        return false;
      }
      return count < 2;
    },
  });
}

export function useProviderHealth() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: ['observability-providers'] as const,
    queryFn: () => observabilityApi.providers(key!),
    enabled: !!key,
    refetchInterval: 5000,
    retry: (count, err) => {
      if (err instanceof ApiClientError && err.status === 401) {
        openModal();
        return false;
      }
      return count < 2;
    },
  });
}
