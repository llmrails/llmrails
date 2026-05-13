import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, pluginsApi } from '@/lib/api/client';
import type { Plugin, PluginTestRequest } from '@/lib/api/types';

const KEY = 'plugins';

export function usePlugins() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'list'] as const,
    queryFn: () => pluginsApi.list(key!),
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

export function usePlugin(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'detail', id] as const,
    queryFn: () => pluginsApi.get(key!, id),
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

export function useCreatePlugin() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Plugin) => pluginsApi.create(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useUpdatePlugin(id: string) {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Plugin) => pluginsApi.update(key!, id, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useDeletePlugin() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => pluginsApi.delete(key!, id),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useUploadPlugin() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: ({ id, file }: { id: string; file: File }) =>
      pluginsApi.upload(key!, id, file),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function usePluginEvents(id: string | undefined, enabled = true) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'events', id] as const,
    queryFn: () => pluginsApi.events(key!, id!),
    enabled: enabled && !!key && !!id,
    refetchInterval: 5_000,
    retry: (count, err) => {
      if (err instanceof ApiClientError && err.status === 401) {
        openModal();
        return false;
      }
      return count < 2;
    },
  });
}

export function useTestPlugin() {
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: ({ id, envelope }: { id: string; envelope: PluginTestRequest }) =>
      pluginsApi.test(key!, id, envelope),
  });
}
