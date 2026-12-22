// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Image } from 'react-native';

// The adjacent heading names the app. Keep the mark out of the focus order.
export function BrandMark({ size }: { size: number }) {
  return (
    <Image
      source={require('../../assets/capybara.png')}
      accessible={false}
      importantForAccessibility="no"
      fadeDuration={0}
      resizeMode="contain"
      style={{ width: size, height: size }}
    />
  );
}
