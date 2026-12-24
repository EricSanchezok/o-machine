// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const path = require('node:path');
const { getDefaultConfig } = require('expo/metro-config');

const config = getDefaultConfig(__dirname);
// Only the dependency-free view contract is shared with the desktop bundle.
config.watchFolders.push(path.resolve(__dirname, '../../../extensions/ui/client'));
module.exports = config;
