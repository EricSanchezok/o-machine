// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Only adapt known Expo templates. Fail prebuild on a template change rather
// than silently forwarding a live pairing invitation into React Native.
function replaceOnce(input, expected, replacement) {
  const index = input.indexOf(expected);
  if (index < 0 || input.lastIndexOf(expected) !== index) {
    throw new Error(
      `Check the Roamie integration against the generated Expo template at ${expected}`,
    );
  }
  return input.replace(expected, () => replacement);
}

const callbacks = `  public override func application(
    _ application: UIApplication,
    willFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
  ) -> Bool {
    let options = RoamieSystemEntry.shared.prepare(launchOptions)
    return super.application(application, willFinishLaunchingWithOptions: options)
  }

  public override func application(
    _ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
  ) {
    RoamieSystemEntry.shared.registered(deviceToken)
  }

  public override func application(
    _ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error
  ) {
    RoamieSystemEntry.shared.registrationFailed()
  }
`;

function installEntry(source) {
  if (source.includes('import RoamieCoreBridge')) {
    for (const expected of [
      callbacks,
      'if RoamieSystemEntry.shared.open(url) { return true }',
      'launchOptions: safeOptions)',
      'didFinishLaunchingWithOptions: safeOptions)',
    ]) {
      replaceOnce(source, expected, expected);
    }
    return source;
  }
  let next = replaceOnce(
    source,
    'import ReactAppDependencyProvider',
    'import ReactAppDependencyProvider\ninternal import RoamieCoreBridge',
  );
  next = replaceOnce(next, '  // Linking API', `${callbacks}\n  // Linking API`);
  next = replaceOnce(
    next,
    '    let delegate = ReactNativeDelegate()',
    '    let safeOptions = RoamieSystemEntry.shared.prepare(launchOptions)\n    let delegate = ReactNativeDelegate()',
  );
  next = replaceOnce(next, 'launchOptions: launchOptions)', 'launchOptions: safeOptions)');
  next = replaceOnce(
    next,
    'didFinishLaunchingWithOptions: launchOptions)',
    'didFinishLaunchingWithOptions: safeOptions)',
  );
  return replaceOnce(
    next,
    '    return super.application(app, open: url, options: options)',
    '    if RoamieSystemEntry.shared.open(url) { return true }\n    return super.application(app, open: url, options: options)',
  );
}

function installBindings(podfile) {
  const pod = "  pod 'RoamieBindings', :path => '../../target/native/ios'";
  if (podfile.includes(pod)) return replaceOnce(podfile, pod, pod);
  const declaration = `  unless File.directory?(File.expand_path('../../target/native/ios/RoamieCore.xcframework', __dir__))
    raise 'Build the Roamie iOS bindings with node scripts/build-ffi.mjs ios from apps/roamie before pod install'
  end
${pod}`;
  return replaceOnce(podfile, '  use_expo_modules!', `${declaration}\n  use_expo_modules!`);
}

module.exports = { installBindings, installEntry };
