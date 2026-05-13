import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, settingsApi } from '@/lib/api/client';
import type { RuntimeSettings } from '@/lib/api/types';

const KEY = 'runtime-settings';

export function useRuntimeSettings() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY] as const,
    queryFn: () => settingsApi.getRuntime(key!),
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

export function useUpdateRuntimeSettings() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: RuntimeSettings) => settingsApi.putRuntime(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}
