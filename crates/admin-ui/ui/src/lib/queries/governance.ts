import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import {
  ApiClientError,
  accessProfilesApi,
  businessUnitsApi,
  customersApi,
  teamsApi,
  usersApi,
} from '@/lib/api/client';
import type {
  AccessProfile,
  BusinessUnit,
  Customer,
  ItemResponse,
  ListResponse,
  Team,
  User,
} from '@/lib/api/types';

function entityHooks<T>(
  key: string,
  api: {
    list: (k: string) => Promise<ListResponse<T>>;
    get: (k: string, id: string) => Promise<ItemResponse<T>>;
    create: (k: string, data: T) => Promise<ItemResponse<T>>;
    update: (k: string, id: string, data: T) => Promise<ItemResponse<T>>;
    delete: (k: string, id: string) => Promise<{ deleted: number; key: string }>;
  },
) {
  const all = [key] as const;
  const list = () => [...all, 'list'] as const;
  const detail = (id: string) => [...all, 'detail', id] as const;

  function useList() {
    const { key: adminKey, openModal } = useAdminKey();
    return useQuery({
      queryKey: list(),
      queryFn: () => api.list(adminKey!),
      enabled: !!adminKey,
      retry: (count, err) => {
        if (err instanceof ApiClientError && err.status === 401) {
          openModal();
          return false;
        }
        return count < 2;
      },
    });
  }
  function useOne(id: string) {
    const { key: adminKey, openModal } = useAdminKey();
    return useQuery({
      queryKey: detail(id),
      queryFn: () => api.get(adminKey!, id),
      enabled: !!adminKey && !!id,
      retry: (count, err) => {
        if (err instanceof ApiClientError && err.status === 401) {
          openModal();
          return false;
        }
        return count < 2;
      },
    });
  }
  function useCreate() {
    const qc = useQueryClient();
    const { key: adminKey } = useAdminKey();
    return useMutation({
      mutationFn: (data: T) => api.create(adminKey!, data),
      onSuccess: () => qc.invalidateQueries({ queryKey: list() }),
    });
  }
  function useUpdate(id: string) {
    const qc = useQueryClient();
    const { key: adminKey } = useAdminKey();
    return useMutation({
      mutationFn: (data: T) => api.update(adminKey!, id, data),
      onSuccess: () => {
        qc.invalidateQueries({ queryKey: list() });
        qc.invalidateQueries({ queryKey: detail(id) });
      },
    });
  }
  function useDelete() {
    const qc = useQueryClient();
    const { key: adminKey } = useAdminKey();
    return useMutation({
      mutationFn: (id: string) => api.delete(adminKey!, id),
      onSuccess: () => qc.invalidateQueries({ queryKey: list() }),
    });
  }

  return { useList, useOne, useCreate, useUpdate, useDelete };
}

export const usersQ = entityHooks<User>('users', usersApi);
export const teamsQ = entityHooks<Team>('teams', teamsApi);
export const customersQ = entityHooks<Customer>('customers', customersApi);
export const businessUnitsQ = entityHooks<BusinessUnit>(
  'businessUnits',
  businessUnitsApi,
);
export const accessProfilesQ = entityHooks<AccessProfile>(
  'accessProfiles',
  accessProfilesApi,
);
