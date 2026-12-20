// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Lexer, type Token, type Tokens } from 'marked';
import { memo, type ReactNode, useMemo } from 'react';
import { Linking, ScrollView, View } from 'react-native';
import { Text } from '../primitives/Text';
import { useTheme } from '../Theme';
import { radius, space, typography } from '../tokens';

// Never load remote images, execute HTML or hand an arbitrary URI to the OS.
function inline(tokens: Token[] = [], depth = 0): ReactNode {
  return tokens.map((token, index) => {
    const key = index + '-' + token.type;
    if (depth >= 12) return token.raw;
    const children =
      'tokens' in token && token.tokens
        ? inline(token.tokens, depth + 1)
        : 'text' in token
          ? token.text
          : token.raw;
    switch (token.type) {
      case 'br':
        return '\n';
      case 'strong':
        return (
          <Text key={key} style={{ fontWeight: '700' }}>
            {children}
          </Text>
        );
      case 'em':
        return (
          <Text key={key} style={{ fontStyle: 'italic' }}>
            {children}
          </Text>
        );
      case 'del':
        return (
          <Text key={key} style={{ textDecorationLine: 'line-through' }}>
            {children}
          </Text>
        );
      case 'codespan':
        return (
          <Text key={key} variant="code">
            {token.text}
          </Text>
        );
      case 'link': {
        const url = (token as Tokens.Link).href;
        return /^https:\/\/[^\s]+$/i.test(url) ? (
          <Text
            key={key}
            accessibilityRole="link"
            tone="live"
            style={{ textDecorationLine: 'underline' }}
            onPress={() => {
              void Linking.openURL(url).catch(() => {});
            }}
          >
            {children}
          </Text>
        ) : (
          children
        );
      }
      default:
        return children;
    }
  });
}

export const Markdown = memo(function Markdown({ text }: { text: string }) {
  const { colors } = useTheme();
  const tokens = useMemo(() => {
    if (text.length > 65_536) return null;
    try {
      return Lexer.lex(text, { gfm: true, breaks: true });
    } catch {
      return null;
    }
  }, [text]);
  if (!tokens) return <Text selectable>{text}</Text>;
  return (
    <View style={{ gap: space.small }}>
      {tokens.map((token, index) => {
        const key = index + '-' + token.type;
        switch (token.type) {
          case 'space':
            return null;
          case 'code':
            return (
              <ScrollView
                key={key}
                horizontal
                style={{ backgroundColor: colors.raised, borderRadius: radius.small }}
              >
                <Text selectable variant="code" style={{ padding: space.medium }}>
                  {token.text}
                </Text>
              </ScrollView>
            );
          case 'hr':
            return <View key={key} style={{ height: 1, backgroundColor: colors.divider }} />;
          case 'heading':
            return (
              <Text
                key={key}
                accessibilityRole="header"
                selectable
                variant={token.depth < 3 ? 'heading' : 'title'}
              >
                {inline(token.tokens)}
              </Text>
            );
          case 'list':
            return (
              <View key={key} style={{ gap: space.tiny }}>
                {(token as Tokens.List).items.map((item, i) => (
                  <View
                    // biome-ignore lint/suspicious/noArrayIndexKey: list items in a committed message never reorder.
                    key={i + '-' + item.type}
                    style={{ flexDirection: 'row', gap: space.small }}
                  >
                    <Text tone="secondary">
                      {token.ordered ? String(Number(token.start) + i) + '.' : '•'}
                    </Text>
                    <Text selectable style={{ flex: 1 }}>
                      {inline(item.tokens)}
                    </Text>
                  </View>
                ))}
              </View>
            );
          case 'blockquote':
            return (
              <Text selectable key={key} tone="secondary" style={{ paddingLeft: space.medium }}>
                {inline(token.tokens)}
              </Text>
            );
          case 'table':
            return (
              <ScrollView horizontal key={key}>
                <Text selectable style={typography.code}>
                  {token.raw.trim()}
                </Text>
              </ScrollView>
            );
          default:
            return (
              <Text selectable key={key}>
                {'tokens' in token && token.tokens ? inline(token.tokens) : token.raw}
              </Text>
            );
        }
      })}
    </View>
  );
});
