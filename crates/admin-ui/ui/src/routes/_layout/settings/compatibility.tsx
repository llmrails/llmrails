import { createFileRoute } from '@tanstack/react-router';
import { Plug } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { InfoPage } from '@/components/layout/info-page';

export const Route = createFileRoute('/_layout/settings/compatibility')({
  component: CompatibilityPage,
});

function CompatibilityPage() {
  const { t } = useTranslation();
  return (
    <InfoPage
      icon={Plug}
      title={t('settingsCompat.title')}
      intro={t('settingsCompat.intro')}
      badgeKey="settingsCompat.readOnly"
      sections={[
        {
          title: t('settingsCompat.supported.title'),
          rows: [
            {
              label: '/v1/chat/completions',
              value: 'OpenAI chat (native)',
              hint: t('settingsCompat.supported.chatHint'),
            },
            {
              label: '/v1/responses',
              value: 'OpenAI responses (native)',
              hint: t('settingsCompat.supported.responsesHint'),
            },
            {
              label: '/v1/messages',
              value: 'Anthropic messages → chat',
              hint: t('settingsCompat.supported.messagesHint'),
            },
            {
              label: '/v1/embeddings',
              value: 'OpenAI embeddings (native)',
              hint: t('settingsCompat.supported.embeddingsHint'),
            },
            {
              label: '/v1/moderations',
              value: 'OpenAI moderations passthrough',
              hint: t('settingsCompat.supported.moderationsHint'),
            },
          ],
        },
        {
          title: t('settingsCompat.providers.title'),
          rows: [
            {
              label: t('settingsCompat.providers.openaiLike'),
              value: 'openai, azure, openrouter, deepseek, groq, mistral, …',
              hint: t('settingsCompat.providers.openaiHint'),
            },
            {
              label: t('settingsCompat.providers.anthropic'),
              value: 'anthropic',
              hint: t('settingsCompat.providers.anthropicHint'),
            },
            {
              label: t('settingsCompat.providers.gemini'),
              value: 'gemini',
              hint: t('settingsCompat.providers.geminiHint'),
            },
            {
              label: t('settingsCompat.providers.bedrock'),
              value: 'bedrock',
              hint: t('settingsCompat.providers.bedrockHint'),
            },
          ],
        },
      ]}
    />
  );
}
