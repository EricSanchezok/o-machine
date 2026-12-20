// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { createContext, type PropsWithChildren, useContext, useEffect, useState } from 'react';
import { AccessibilityInfo, useColorScheme } from 'react-native';
import { type Appearance, palettes } from './tokens';

const ThemeContext = createContext({
  colors: palettes.light as typeof palettes.dark,
  dark: false,
  reduceMotion: true,
});

export function ThemeProvider({
  preference,
  children,
}: PropsWithChildren<{ preference: Appearance }>) {
  const system = useColorScheme();
  const dark = (preference === 'system' ? system : preference) === 'dark';
  const [reduceMotion, setReduced] = useState(true);
  useEffect(() => {
    const subscription = AccessibilityInfo.addEventListener('reduceMotionChanged', setReduced);
    void AccessibilityInfo.isReduceMotionEnabled().then(setReduced);
    return () => subscription.remove();
  }, []);
  return (
    <ThemeContext.Provider
      value={{ colors: dark ? palettes.dark : palettes.light, dark, reduceMotion }}
    >
      {children}
    </ThemeContext.Provider>
  );
}

export function useTheme() {
  return useContext(ThemeContext);
}
