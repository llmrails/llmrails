import { Link, useRouterState } from '@tanstack/react-router';
import {
  Activity,
  BookOpen,
  Boxes,
  Building2,
  ChevronDown,
  ChevronRight,
  ChevronsUpDown,
  Cog,
  Database,
  DollarSign,
  FileText,
  KeyRound,
  Languages,
  LayoutDashboard,
  Lock,
  type LucideIcon,
  MessageSquare,
  Monitor,
  Moon,
  Network,
  Plug,
  Puzzle,
  Scale,
  ScrollText,
  Server,
  Settings as SettingsIcon,
  Shield,
  Shuffle,
  Sliders,
  Sparkles,
  Sun,
  Users,
  Wrench,
  Zap,
} from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { useTheme } from '@/components/theme-provider';
import { Badge } from '@/components/ui/badge';
import { useAdminKey } from '@/hooks/use-admin-key';
import { cn } from '@/lib/utils';

type NavLeaf = {
  type: 'leaf';
  to: string;
  labelKey: string;
  icon: LucideIcon;
  comingSoon?: boolean;
};

type NavGroup = {
  type: 'group';
  groupKey: string;
  labelKey: string;
  icon: LucideIcon;
  items: NavLeaf[];
};

type NavEntry = NavLeaf | NavGroup;

type NavSection = {
  labelKey: string;
  entries: NavEntry[];
};

const NAV_SECTIONS: NavSection[] = [
  {
    labelKey: 'nav.section.platform',
    entries: [
      {
        type: 'leaf',
        to: '/dashboard',
        labelKey: 'nav.dashboard',
        icon: LayoutDashboard,
      },
      {
        type: 'leaf',
        to: '/playground',
        labelKey: 'nav.playground',
        icon: Sparkles,
      },
    ],
  },
  {
    labelKey: 'nav.section.models',
    entries: [
      {
        type: 'leaf',
        to: '/providers',
        labelKey: 'nav.providers',
        icon: Server,
      },
      {
        type: 'leaf',
        to: '/models',
        labelKey: 'nav.modelCatalog',
        icon: Boxes,
      },
      {
        type: 'leaf',
        to: '/model-limits',
        labelKey: 'nav.modelLimits',
        icon: Sliders,
      },
      {
        type: 'leaf',
        to: '/routing-rules',
        labelKey: 'nav.routingRules',
        icon: Shuffle,
      },
    ],
  },
  {
    labelKey: 'nav.section.governance',
    entries: [
      {
        type: 'group',
        groupKey: 'governance',
        labelKey: 'nav.governance',
        icon: Scale,
        items: [
          {
            type: 'leaf',
            to: '/apikeys',
            labelKey: 'nav.virtualKeys',
            icon: KeyRound,
          },
          {
            type: 'leaf',
            to: '/governance/customers',
            labelKey: 'nav.customers',
            icon: Building2,
          },
          {
            type: 'leaf',
            to: '/governance/teams',
            labelKey: 'nav.teams',
            icon: Users,
          },
          {
            type: 'leaf',
            to: '/governance/business-units',
            labelKey: 'nav.businessUnits',
            icon: Building2,
          },
          {
            type: 'leaf',
            to: '/governance/users',
            labelKey: 'nav.users',
            icon: Users,
          },
          {
            type: 'leaf',
            to: '/governance/access-profiles',
            labelKey: 'nav.accessProfiles',
            icon: Lock,
          },
          {
            type: 'leaf',
            to: '/governance/rbac',
            labelKey: 'nav.rbac',
            icon: Shield,
          },
          {
            type: 'leaf',
            to: '/governance/scim',
            labelKey: 'nav.scim',
            icon: Network,
          },
        ],
      },
      {
        type: 'group',
        groupKey: 'guardrails',
        labelKey: 'nav.guardrails',
        icon: Shield,
        items: [
          {
            type: 'leaf',
            to: '/guardrails/configuration',
            labelKey: 'nav.guardrailsConfiguration',
            icon: SettingsIcon,
          },
          {
            type: 'leaf',
            to: '/guardrails/providers',
            labelKey: 'nav.guardrailsProviders',
            icon: Server,
          },
        ],
      },
      {
        type: 'group',
        groupKey: 'mcp',
        labelKey: 'nav.mcp',
        icon: Wrench,
        items: [
          {
            type: 'leaf',
            to: '/mcp/registry',
            labelKey: 'nav.mcpRegistry',
            icon: Database,
          },
          {
            type: 'leaf',
            to: '/mcp/tool-groups',
            labelKey: 'nav.mcpToolGroups',
            icon: Wrench,
          },
          {
            type: 'leaf',
            to: '/mcp/settings',
            labelKey: 'nav.mcpSettings',
            icon: SettingsIcon,
          },
          {
            type: 'leaf',
            to: '/mcp/logs',
            labelKey: 'nav.mcpLogs',
            icon: MessageSquare,
          },
        ],
      },
    ],
  },
  {
    labelKey: 'nav.section.observe',
    entries: [
      {
        type: 'leaf',
        to: '/observability',
        labelKey: 'nav.observability',
        icon: Activity,
      },
      {
        type: 'leaf',
        to: '/logs',
        labelKey: 'nav.llmLogs',
        icon: FileText,
      },
      {
        type: 'leaf',
        to: '/audit-logs',
        labelKey: 'nav.auditLogs',
        icon: ScrollText,
      },
      {
        type: 'leaf',
        to: '/spend',
        labelKey: 'nav.spend',
        icon: DollarSign,
      },
      {
        type: 'leaf',
        to: '/budgets',
        labelKey: 'nav.budgets',
        icon: DollarSign,
      },
      {
        type: 'leaf',
        to: '/webhooks',
        labelKey: 'nav.webhooks',
        icon: Network,
      },
    ],
  },
  {
    labelKey: 'nav.section.extensions',
    entries: [
      {
        type: 'leaf',
        to: '/custom-pricing',
        labelKey: 'nav.customPricing',
        icon: DollarSign,
      },
      {
        type: 'leaf',
        to: '/plugins',
        labelKey: 'nav.plugins',
        icon: Puzzle,
      },
      {
        type: 'leaf',
        to: '/prompt-repo',
        labelKey: 'nav.promptRepo',
        icon: BookOpen,
      },
    ],
  },
  {
    labelKey: 'nav.section.settings',
    entries: [
      {
        type: 'group',
        groupKey: 'settings',
        labelKey: 'nav.settings',
        icon: SettingsIcon,
        items: [
          {
            type: 'leaf',
            to: '/settings',
            labelKey: 'nav.settingsGeneral',
            icon: Cog,
          },
          {
            type: 'leaf',
            to: '/cluster',
            labelKey: 'nav.cluster',
            icon: Server,
          },
          {
            type: 'leaf',
            to: '/settings/caching',
            labelKey: 'nav.caching',
            icon: Database,
          },
          {
            type: 'leaf',
            to: '/settings/compatibility',
            labelKey: 'nav.compatibility',
            icon: Plug,
          },
          {
            type: 'leaf',
            to: '/settings/logging',
            labelKey: 'nav.logging',
            icon: FileText,
          },
          {
            type: 'leaf',
            to: '/settings/performance',
            labelKey: 'nav.performance',
            icon: Activity,
          },
          {
            type: 'leaf',
            to: '/settings/security',
            labelKey: 'nav.security',
            icon: Lock,
          },
        ],
      },
    ],
  },
];

const LANGUAGES = [
  { code: 'en', label: 'English' },
  { code: 'zh-CN', label: '简体中文' },
] as const;
const LANG_STORAGE_KEY = 'llmrails-ui-language';
const GROUP_STATE_KEY = 'llmrails-ui-sidebar-groups';

function isActivePath(pathname: string, to: string) {
  return pathname === to || pathname.startsWith(to + '/');
}

function NavLeafItem({ leaf, depth }: { leaf: NavLeaf; depth: number }) {
  const { t } = useTranslation();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const active = isActivePath(pathname, leaf.to);
  const Icon = leaf.icon;

  return (
    <Link
      to={leaf.to}
      className={cn(
        'group flex items-center gap-2.5 rounded-md py-1.5 text-sm transition-colors',
        depth === 0 ? 'px-2' : 'pr-2 pl-7',
        active
          ? 'bg-sidebar-accent font-medium text-sidebar-accent-foreground'
          : 'text-sidebar-foreground hover:bg-sidebar-accent/60 hover:text-sidebar-accent-foreground',
      )}
    >
      <Icon className="h-4 w-4 flex-none" />
      <span className="flex-1 truncate">{t(leaf.labelKey)}</span>
      {leaf.comingSoon && (
        <Badge
          variant="secondary"
          className="h-4 px-1.5 text-[10px] font-normal text-muted-foreground"
        >
          {t('nav.soon')}
        </Badge>
      )}
    </Link>
  );
}

function NavGroupItem({
  group,
  expanded,
  onToggle,
}: {
  group: NavGroup;
  expanded: boolean;
  onToggle: () => void;
}) {
  const { t } = useTranslation();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const Icon = group.icon;
  const containsActive = group.items.some((it) => isActivePath(pathname, it.to));

  return (
    <div>
      <button
        type="button"
        onClick={onToggle}
        className={cn(
          'flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-sm transition-colors',
          containsActive && !expanded
            ? 'bg-sidebar-accent/50 font-medium text-sidebar-accent-foreground'
            : 'text-sidebar-foreground hover:bg-sidebar-accent/60',
        )}
      >
        <Icon className="h-4 w-4 flex-none" />
        <span className="flex-1 truncate text-left">{t(group.labelKey)}</span>
        {expanded ? (
          <ChevronDown className="h-3.5 w-3.5 flex-none text-muted-foreground" />
        ) : (
          <ChevronRight className="h-3.5 w-3.5 flex-none text-muted-foreground" />
        )}
      </button>
      {expanded && (
        <div className="mt-0.5 space-y-0.5">
          {group.items.map((leaf) => (
            <NavLeafItem key={leaf.to} leaf={leaf} depth={1} />
          ))}
        </div>
      )}
    </div>
  );
}

function loadGroupState(): Record<string, boolean> {
  if (typeof window === 'undefined') return {};
  try {
    const raw = window.localStorage.getItem(GROUP_STATE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === 'object' ? parsed : {};
  } catch {
    return {};
  }
}

function persistGroupState(state: Record<string, boolean>) {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem(GROUP_STATE_KEY, JSON.stringify(state));
  } catch {
    /* ignore */
  }
}

export function DashboardSidebar() {
  const { t, i18n } = useTranslation();
  const { theme, setTheme } = useTheme();
  const { key, openModal } = useAdminKey();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const [themeOpen, setThemeOpen] = useState(false);
  const [langOpen, setLangOpen] = useState(false);
  const themeRef = useRef<HTMLDivElement>(null);
  const langRef = useRef<HTMLDivElement>(null);
  const maskedKey = key ? t('sidebar.apiKeySet') : t('sidebar.noApiKey');

  const [groupState, setGroupState] = useState<Record<string, boolean>>(() => {
    const stored = loadGroupState();
    const initial: Record<string, boolean> = {};
    for (const section of NAV_SECTIONS) {
      for (const entry of section.entries) {
        if (entry.type === 'group') {
          if (stored[entry.groupKey] !== undefined) {
            initial[entry.groupKey] = stored[entry.groupKey];
          } else {
            initial[entry.groupKey] = entry.items.some((it) =>
              isActivePath(pathname, it.to),
            );
          }
        }
      }
    }
    return initial;
  });

  function toggleGroup(key: string) {
    setGroupState((prev) => {
      const next = { ...prev, [key]: !prev[key] };
      persistGroupState(next);
      return next;
    });
  }

  useEffect(() => {
    if (!langOpen && !themeOpen) return;

    function onDown(e: MouseEvent) {
      if (!themeRef.current?.contains(e.target as Node)) setThemeOpen(false);
      if (!langRef.current?.contains(e.target as Node)) setLangOpen(false);
    }

    document.addEventListener('mousedown', onDown);
    return () => document.removeEventListener('mousedown', onDown);
  }, [langOpen, themeOpen]);

  useEffect(() => {
    setGroupState((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const section of NAV_SECTIONS) {
        for (const entry of section.entries) {
          if (
            entry.type === 'group' &&
            !next[entry.groupKey] &&
            entry.items.some((it) => isActivePath(pathname, it.to))
          ) {
            next[entry.groupKey] = true;
            changed = true;
          }
        }
      }
      if (changed) persistGroupState(next);
      return changed ? next : prev;
    });
  }, [pathname]);

  const currentLanguage =
    LANGUAGES.find((item) => item.code === i18n.resolvedLanguage)?.code ?? 'en';

  return (
    <div className="flex h-full flex-col bg-sidebar">
      {/* Header */}
      <div className="flex h-14 items-center gap-2.5 border-b border-sidebar-border px-4">
        <div className="flex h-8 w-8 flex-none items-center justify-center rounded-lg bg-primary">
          <Zap className="h-4 w-4 text-primary-foreground" strokeWidth={2.5} />
        </div>
        <span className="text-[15px] font-semibold tracking-tight text-sidebar-foreground">
          {t('sidebar.appName')}
        </span>
        <div className="relative ml-auto" ref={themeRef}>
          <button
            type="button"
            onClick={() => setThemeOpen((v) => !v)}
            className="inline-flex h-8 w-8 items-center justify-center rounded-md border border-sidebar-border text-sidebar-foreground transition-colors hover:bg-sidebar-accent/60"
            aria-label={t('sidebar.theme')}
            title={t('sidebar.theme')}
          >
            {theme === 'dark' ? (
              <Moon className="h-4 w-4" />
            ) : theme === 'light' ? (
              <Sun className="h-4 w-4" />
            ) : (
              <Monitor className="h-4 w-4" />
            )}
          </button>

          {themeOpen && (
            <div className="absolute top-full right-0 z-50 mt-1 w-36 overflow-hidden rounded-lg border border-sidebar-border bg-sidebar shadow-[0_6px_24px_rgba(0,0,0,0.1)]">
              <button
                type="button"
                className={cn(
                  'flex h-8 w-full items-center gap-2 px-3 text-left text-xs text-sidebar-foreground hover:bg-sidebar-accent/60',
                  theme === 'system' &&
                    'bg-sidebar-accent font-medium text-sidebar-accent-foreground',
                )}
                onClick={() => {
                  setTheme('system');
                  setThemeOpen(false);
                }}
              >
                <Monitor className="h-3.5 w-3.5" />
                {t('sidebar.themeSystem')}
              </button>
              <button
                type="button"
                className={cn(
                  'flex h-8 w-full items-center gap-2 px-3 text-left text-xs text-sidebar-foreground hover:bg-sidebar-accent/60',
                  theme === 'light' &&
                    'bg-sidebar-accent font-medium text-sidebar-accent-foreground',
                )}
                onClick={() => {
                  setTheme('light');
                  setThemeOpen(false);
                }}
              >
                <Sun className="h-3.5 w-3.5" />
                {t('sidebar.themeLight')}
              </button>
              <button
                type="button"
                className={cn(
                  'flex h-8 w-full items-center gap-2 px-3 text-left text-xs text-sidebar-foreground hover:bg-sidebar-accent/60',
                  theme === 'dark' &&
                    'bg-sidebar-accent font-medium text-sidebar-accent-foreground',
                )}
                onClick={() => {
                  setTheme('dark');
                  setThemeOpen(false);
                }}
              >
                <Moon className="h-3.5 w-3.5" />
                {t('sidebar.themeDark')}
              </button>
            </div>
          )}
        </div>
        <div className="relative" ref={langRef}>
          <button
            type="button"
            onClick={() => setLangOpen((v) => !v)}
            className="inline-flex h-8 w-8 items-center justify-center rounded-md border border-sidebar-border text-sidebar-foreground transition-colors hover:bg-sidebar-accent/60"
            aria-label={t('sidebar.language')}
            title={t('sidebar.language')}
          >
            <Languages className="h-4 w-4" />
          </button>

          {langOpen && (
            <div className="absolute top-full right-0 z-50 mt-1 w-36 overflow-hidden rounded-lg border border-sidebar-border bg-sidebar shadow-[0_6px_24px_rgba(0,0,0,0.1)]">
              {LANGUAGES.map((item) => (
                <button
                  key={item.code}
                  type="button"
                  className={cn(
                    'flex h-8 w-full items-center px-3 text-left text-xs text-sidebar-foreground hover:bg-sidebar-accent/60',
                    currentLanguage === item.code &&
                      'bg-sidebar-accent font-medium text-sidebar-accent-foreground',
                  )}
                  onClick={() => {
                    if (typeof window !== 'undefined') {
                      window.localStorage.setItem(LANG_STORAGE_KEY, item.code);
                    }
                    i18n.changeLanguage(item.code);
                    setLangOpen(false);
                  }}
                >
                  {item.label}
                </button>
              ))}
            </div>
          )}
        </div>
      </div>

      {/* Nav */}
      <nav className="flex-1 overflow-y-auto p-2">
        {NAV_SECTIONS.map((section) => (
          <div key={section.labelKey} className="mb-3">
            <p className="mb-1 px-2 text-[11px] font-semibold tracking-wider text-muted-foreground uppercase">
              {t(section.labelKey)}
            </p>
            <div className="space-y-0.5">
              {section.entries.map((entry) =>
                entry.type === 'leaf' ? (
                  <NavLeafItem key={entry.to} leaf={entry} depth={0} />
                ) : (
                  <NavGroupItem
                    key={entry.groupKey}
                    group={entry}
                    expanded={!!groupState[entry.groupKey]}
                    onToggle={() => toggleGroup(entry.groupKey)}
                  />
                ),
              )}
            </div>
          </div>
        ))}
      </nav>

      {/* Footer — click to open admin key modal */}
      <button
        type="button"
        onClick={openModal}
        className="flex h-14 w-full cursor-pointer items-center gap-2.5 border-t border-sidebar-border px-4 transition-colors hover:bg-sidebar-accent/60"
      >
        <div className="flex h-8 w-8 flex-none items-center justify-center rounded-full bg-primary text-[13px] font-semibold text-primary-foreground">
          A
        </div>
        <div className="min-w-0 flex-1 text-left">
          <p className="truncate text-[13px] leading-tight font-medium text-sidebar-foreground">
            {t('sidebar.adminUser')}
          </p>
          <p className="truncate text-[11px] text-muted-foreground">
            {maskedKey}
          </p>
        </div>
        <ChevronsUpDown className="h-4 w-4 flex-none text-muted-foreground" />
      </button>
    </div>
  );
}
