import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, webhooksApi } from '@/lib/api/client';
import type { Webhook } from '@/lib/api/types';

export const webhookKeys = {
  all: ['webhooks'] as const,
  list: () => [...webhookKeys.all, 'list'] as const,
  detail: (id: string) => [...webhookKeys.all, 'detail', id] as const,
};

export function useWebhooks() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: webhookKeys.list(),
    queryFn: () => webhooksApi.list(key!),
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

export function useWebhook(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: webhookKeys.detail(id),
    queryFn: () => webhooksApi.get(key!, id),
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

export function useCreateWebhook() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Webhook) => webhooksApi.create(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: webhookKeys.list() }),
  });
}

export function useUpdateWebhook(id: string) {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Webhook) => webhooksApi.update(key!, id, data),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: webhookKeys.list() });
      qc.invalidateQueries({ queryKey: webhookKeys.detail(id) });
    },
  });
}

export function useDeleteWebhook() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => webhooksApi.delete(key!, id),
    onSuccess: () => qc.invalidateQueries({ queryKey: webhookKeys.list() }),
  });
}
