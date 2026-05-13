import { useQuery } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import { ApiClientError, auditApi, logsApi } from '@/lib/api/client';

export type LogsFilters = {
  limit?: number;
  offset?: number;
  status?: 'ok' | 'error';
  model_name?: string;
  requested_model?: string;
  key_id?: string;
  provider_id?: string;
  contains?: string;
};

export function useLogs(filters: LogsFilters) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: ['logs', filters],
    queryFn: () => logsApi.list(key!, filters),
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

export type AuditFilters = {
  limit?: number;
  actor?: string;
  resource?: string;
};

export function useAuditLog(filters: AuditFilters) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: ['audit', filters],
    queryFn: () => auditApi.list(key!, filters),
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
