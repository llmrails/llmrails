import { useMutation, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { cacheApi } from '@/lib/api/client';

export function usePurgeCache() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (routeName?: string) => cacheApi.purge(key!, routeName),
    onSuccess: () => qc.invalidateQueries({ queryKey: ['logs'] }),
  });
}
