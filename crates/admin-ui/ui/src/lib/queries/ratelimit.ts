import { useQuery } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, ratelimitApi } from '@/lib/api/client';

export function useRatelimitStats(scope: 'model' | 'apikey' = 'model') {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: ['ratelimit-stats', scope] as const,
    queryFn: () => ratelimitApi.stats(key!, scope),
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
