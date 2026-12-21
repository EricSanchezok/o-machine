// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronLeft from 'lucide-react-native/icons/chevron-left';
import ChevronRight from 'lucide-react-native/icons/chevron-right';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { type ReactNode, useState } from 'react';
import { ActivityIndicator, View } from 'react-native';
import { failureTitle } from '../../bridge/failure';
import { serviceKind } from '../../bridge/services';
import type { Service } from '../../bridge/types';
import { Action } from '../../design/primitives/Action';
import { EmptyState, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

export interface ServiceProps {
  generation: string;
  target: Service;
  machineName: string;
  back: () => void;
}

type ResourceState = { loading: boolean; error?: unknown; refresh: () => void };
export function ServicePage({
  title,
  target,
  back,
  source,
  emptyMessage,
  children,
  search,
}: {
  title: string;
  target: Service;
  back: () => void;
  source: ResourceState;
  emptyMessage?: string;
  children: ReactNode;
  search?: ReactNode;
}) {
  const { t } = useLanguage();
  return (
    <Page
      title={title}
      back={back}
      action={
        <Action
          iconOnly
          icon={RefreshCw}
          label={t('refresh')}
          onPress={source.refresh}
          disabled={source.loading}
        />
      }
    >
      {serviceKind(target) !== target.namespace && (
        <Text variant="detail" tone="secondary">
          {t('serviceInstance', { name: target.namespace })}
        </Text>
      )}
      {search}
      {source.loading ? (
        <ActivityIndicator accessibilityLabel={t('loading')} />
      ) : source.error ? (
        <Text tone="danger">{t(failureTitle(source.error))}</Text>
      ) : emptyMessage ? (
        <EmptyState title={emptyMessage} />
      ) : (
        children
      )}
    </Page>
  );
}

// A detail request belongs to exactly one list result. An old request can
// finish after a refresh, reconnect or query change and must stay dismissed.
export function useServiceDetail<T>(page: { value?: unknown; loading: boolean }) {
  const [selection, setSelection] = useState<{ owner: unknown; value: T }>();
  const current = !page.loading && selection?.owner === page.value ? selection?.value : undefined;
  function show(value?: T) {
    setSelection(value === undefined ? undefined : { owner: page.value, value });
  }
  return [current, show] as const;
}

export function usePageCursor() {
  const [history, setHistory] = useState<string[]>([]);
  return {
    cursor: history.at(-1) ?? null,
    previous: () => setHistory((items) => items.slice(0, -1)),
    next: (cursor: string) => setHistory((items) => [...items, cursor]),
  };
}

export function PageControls({
  page,
  next,
}: {
  page: ReturnType<typeof usePageCursor>;
  next: string | null;
}) {
  const { t } = useLanguage();
  if (!page.cursor && !next) return null;
  return (
    <View style={{ flexDirection: 'row', gap: space.small, flexWrap: 'wrap' }}>
      {page.cursor && (
        <Action label={t('previousPage')} icon={ChevronLeft} onPress={page.previous} />
      )}
      {next && <Action label={t('nextPage')} icon={ChevronRight} onPress={() => page.next(next)} />}
    </View>
  );
}
