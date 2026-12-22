// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Search from 'lucide-react-native/icons/search';
import { useCallback, useState } from 'react';
import { Keyboard, View } from 'react-native';
import { service } from '../../bridge/client';
import { useCommand, useResource } from '../../bridge/operations';
import type { MemoryEntry } from '../../bridge/services';
import { Action, Row } from '../../design/primitives/Action';
import { Field } from '../../design/primitives/Field';
import { Group } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';
import { ServicePage, type ServiceProps } from './ServicePage';
import { useServiceDetail } from './useServiceDetail';

const kinds = {
  observation: 'memoryObservation',
  experience: 'memoryExperience',
  world: 'memoryWorld',
} as const;

export function MemoryScreen({ generation, target, back }: ServiceProps) {
  const { t, language } = useLanguage();
  const { namespace } = target;
  const canInspect = target.actions.includes('inspect');
  const [input, setInput] = useState('');
  const [query, setQuery] = useState('');
  const { busy, run } = useCommand();
  const source = useResource(
    useCallback(
      () => service(generation, namespace, 'search_memory', { query }),
      [generation, namespace, query],
    ),
  );
  const [entry, setEntry] = useServiceDetail<MemoryEntry>(source);
  function search() {
    Keyboard.dismiss();
    if (query === input.trim()) source.refresh();
    else setQuery(input.trim());
  }
  function description(item: MemoryEntry) {
    return [item.bank, t(kinds[item.kind]), formatMoment(item.ingested_at_ms, language)].join(
      ' · ',
    );
  }
  const field = (
    <View style={{ flexDirection: 'row', alignItems: 'center', gap: space.small }}>
      <Field
        label={t('memorySearch')}
        style={{ flex: 1 }}
        value={input}
        onChangeText={setInput}
        returnKeyType="search"
        onSubmitEditing={search}
        maxLength={1000}
      />
      <Action label={t('search')} iconOnly tone="primary" icon={Search} onPress={search} />
    </View>
  );
  return (
    <ServicePage
      title={t('memory')}
      target={target}
      source={source}
      back={back}
      search={field}
      emptyMessage={!source.value?.length ? t(query ? 'noMatchingMemory' : 'noMemory') : undefined}
    >
      <Group title={query ? t('memoryMatching', { query }) : t('memoryRecent')}>
        {source.value?.map((item) => (
          <Row
            key={item.id}
            title={item.content}
            detail={description(item)}
            titleLines={canInspect ? 3 : undefined}
            disabled={busy}
            disclosure={canInspect}
            onPress={
              canInspect
                ? () =>
                    run(async () =>
                      setEntry(
                        await service(generation, namespace, 'read_memory', { memory_id: item.id }),
                      ),
                    )
                : undefined
            }
          />
        ))}
      </Group>
      {entry && (
        <Sheet title={t('memoryDetail')} dismiss={() => setEntry(undefined)}>
          <Text tone="secondary" variant="detail">
            {description(entry)}
          </Text>
          <Text selectable>{entry.content}</Text>
          {!!entry.tags.length && (
            <Text variant="detail" tone="secondary">
              {entry.tags.join(' · ')}
            </Text>
          )}
        </Sheet>
      )}
    </ServicePage>
  );
}
