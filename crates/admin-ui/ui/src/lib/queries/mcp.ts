import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

import { useAdminKey } from '@/hooks/use-admin-key';
import {
  ApiClientError,
  mcpActivityApi,
  mcpServersApi,
  mcpStatsApi,
  mcpToolGroupsApi,
} from '@/lib/api/client';
import type { McpServer, McpToolGroup } from '@/lib/api/types';

const KEY = 'mcp-servers';
const GROUP_KEY = 'mcp-tool-groups';
const STATS_KEY = 'mcp-stats';
const ACTIVITY_KEY = 'mcp-activity';

function commonRetry(openModal: () => void) {
  return (count: number, err: unknown) => {
    if (err instanceof ApiClientError && err.status === 401) {
      openModal();
      return false;
    }
    return count < 2;
  };
}

export function useMcpServers() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'list'] as const,
    queryFn: () => mcpServersApi.list(key!),
    enabled: !!key,
    retry: commonRetry(openModal),
  });
}

export function useMcpServer(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'detail', id] as const,
    queryFn: () => mcpServersApi.get(key!, id),
    enabled: !!key && !!id,
    retry: commonRetry(openModal),
  });
}

export function useMcpServerTools(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [KEY, 'tools', id] as const,
    queryFn: () => mcpServersApi.tools(key!, id),
    enabled: !!key && !!id,
    refetchInterval: 5000,
    retry: commonRetry(openModal),
  });
}

export function useCreateMcpServer() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: McpServer) => mcpServersApi.create(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useUpdateMcpServer(id: string) {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: McpServer) => mcpServersApi.update(key!, id, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useDeleteMcpServer() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => mcpServersApi.delete(key!, id),
    onSuccess: () => qc.invalidateQueries({ queryKey: [KEY] }),
  });
}

export function useProbeMcpServer() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => mcpServersApi.probe(key!, id),
    onSuccess: (_, id) => {
      qc.invalidateQueries({ queryKey: [KEY, 'tools', id] });
      qc.invalidateQueries({ queryKey: [KEY, 'list'] });
    },
  });
}

// ── Tool groups ─────────────────────────────────────────────────────────────

export function useMcpToolGroups() {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [GROUP_KEY, 'list'] as const,
    queryFn: () => mcpToolGroupsApi.list(key!),
    enabled: !!key,
    retry: commonRetry(openModal),
  });
}

export function useMcpToolGroup(id: string) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [GROUP_KEY, 'detail', id] as const,
    queryFn: () => mcpToolGroupsApi.get(key!, id),
    enabled: !!key && !!id,
    retry: commonRetry(openModal),
  });
}

export function useCreateMcpToolGroup() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: McpToolGroup) => mcpToolGroupsApi.create(key!, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [GROUP_KEY] }),
  });
}

export function useUpdateMcpToolGroup(id: string) {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (data: McpToolGroup) => mcpToolGroupsApi.update(key!, id, data),
    onSuccess: () => qc.invalidateQueries({ queryKey: [GROUP_KEY] }),
  });
}

export function useDeleteMcpToolGroup() {
  const qc = useQueryClient();
  const { key } = useAdminKey();
  return useMutation({
    mutationFn: (id: string) => mcpToolGroupsApi.delete(key!, id),
    onSuccess: () => qc.invalidateQueries({ queryKey: [GROUP_KEY] }),
  });
}

// ── Stats ───────────────────────────────────────────────────────────────────

export function useMcpStats(refetchMs = 5000) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [STATS_KEY] as const,
    queryFn: () => mcpStatsApi.get(key!),
    enabled: !!key,
    refetchInterval: refetchMs,
    retry: commonRetry(openModal),
  });
}

export function useMcpActivity(limit = 100, refetchMs = 3000) {
  const { key, openModal } = useAdminKey();
  return useQuery({
    queryKey: [ACTIVITY_KEY, limit] as const,
    queryFn: () => mcpActivityApi.list(key!, limit),
    enabled: !!key,
    refetchInterval: refetchMs,
    retry: commonRetry(openModal),
  });
}
