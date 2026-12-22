// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { registerRootComponent } from 'expo';
import * as SplashScreen from 'expo-splash-screen';
import { RootApp } from './RootApp';

void SplashScreen.preventAutoHideAsync();
// Let the first screen own the transition. A second native fade would leave
// the centered launch mark over the welcome heading or the conversation.
SplashScreen.setOptions({ duration: 0 });
registerRootComponent(RootApp);
