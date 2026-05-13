import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, promptsApi } from '@/lib/api/client';
import type { Prompt } from '@/lib/api/types';

const KEY = 'prompts';

export function usePrompts() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'list'] as const,
    queryFn: () => promptsApi.list(key!),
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

export function usePrompt(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'detail', id] as const,
    queryFn: () => promptsApi.get(key!, id),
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

export function useCreatePrompt() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Prompt) => promptsApi.create(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useUpdatePrompt(id: string) {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Prompt) => promptsApi.update(key!, id, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useDeletePrompt() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => promptsApi.delete(key!, id),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}
