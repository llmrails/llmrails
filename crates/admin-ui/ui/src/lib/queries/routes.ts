import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, routesApi } from '@/lib/api/client';
import type { Route } from '@/lib/api/types';

export const routeKeys = {
  all: ['routes'] as const,
  list: () => [...routeKeys.all, 'list'] as const,
  detail: (id: string) => [...routeKeys.all, 'detail', id] as const,
};

export function useRoutes() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: routeKeys.list(),
    queryFn: () => routesApi.list(key!),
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

export function useRoute(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: routeKeys.detail(id),
    queryFn: () => routesApi.get(key!, id),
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

export function useCreateRoute() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Route) => routesApi.create(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: routeKeys.list() }),
  });
}

export function useUpdateRoute(id: string) {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: Route) => routesApi.update(key!, id, data),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: routeKeys.list() });
      qc.invalidateQueries({ queryKey: routeKeys.detail(id) });
    },
  });
}

export function useDeleteRoute() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => routesApi.delete(key!, id),
    onSuccess: () => qc.invalidateQueries({ queryKey: routeKeys.list() }),
  });
}
