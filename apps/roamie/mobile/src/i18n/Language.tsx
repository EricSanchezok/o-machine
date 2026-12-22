// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useLocales } from 'expo-localization';
import { createContext, type PropsWithChildren, useContext, useMemo } from 'react';
import { type Language, type LanguagePreference, selectLanguage, translator } from './locale';

const LanguageContext = createContext<{ language: Language; t: ReturnType<typeof translator> }>({
  language: 'en',
  t: translator('en'),
});

export function LanguageProvider({
  preference,
  children,
}: PropsWithChildren<{ preference: LanguagePreference }>) {
  const locales = useLocales();
  const language = selectLanguage(
    preference,
    locales.map((locale) => locale.languageTag),
  );
  const value = useMemo(() => ({ language, t: translator(language) }), [language]);
  return <LanguageContext.Provider value={value}>{children}</LanguageContext.Provider>;
}

export function useLanguage() {
  return useContext(LanguageContext);
}
