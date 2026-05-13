/** @type {import('@docusaurus/plugin-content-docs').SidebarsConfig} */
const sidebars = {
  docs: [
    'introduction/overview',
    {
      type: 'category',
      label: 'Getting Started',
      collapsed: false,
      items: [
        'getting-started/quick-start',
        'getting-started/admin-ui',
      ],
    },
    {
      type: 'category',
      label: 'Core Concepts',
      collapsed: false,
      items: [
        {
          type: 'doc',
          id: 'core-concepts/model-and-api-key',
          label: 'Model and API Key',
        },
        'core-concepts/provider-abstraction',
        'core-concepts/dynamic-configuration',
        'core-concepts/request-lifecycle-hooks',
      ],
    },
    {
      type: 'category',
      label: 'Guides',
      collapsed: false,
      items: [
        'guides/model-management',
        'guides/authentication',
        'guides/rate-limiting',
        'guides/request-streaming',
      ],
    },
    {
      type: 'category',
      label: 'Providers',
      items: [
        'providers/overview',
      ],
    },
    {
      type: 'category',
      label: 'Features',
      items: [
        'features/routes',
        'features/mcp',
        'features/caching',
        'features/budgets-and-spend',
        'features/custom-pricing',
        'features/guardrails',
        'features/webhooks',
        'features/audit-log',
        'features/playground',
        'features/cluster-mode',
      ],
    },
    {
      type: 'category',
      label: 'Deployment',
      items: [
        'deployment/docker',
        'deployment/kubernetes',
        'deployment/etcd',
        'deployment/production-checklist',
      ],
    },
    {
      type: 'category',
      label: 'Observability',
      items: [
        'observability/tracing',
        'observability/metrics',
        'observability/event-log',
      ],
    },
    {
      type: 'category',
      label: 'Integrations',
      items: [
        'integrations/openai-sdk',
        'integrations/anthropic-sdk',
      ],
    },
    {
      type: 'category',
      label: 'Reference',
      items: [
        'reference/configuration',
        'reference/environment-variables',
        'reference/admin-api',
      ],
    },
  ],
};

module.exports = sidebars;
