# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

Pod::Spec.new do |spec|
  spec.name = 'RoamieCoreBridge'
  spec.module_name = 'RoamieCoreBridge'
  spec.version = '0.1.2'
  spec.summary = 'Roamie device host and Expo module.'
  spec.author = 'O-Machine contributors'
  spec.homepage = 'https://github.com/EricSanchezok/o-machine'
  spec.license = { :type => 'MPL-2.0' }
  spec.source = { :git => spec.homepage + '.git', :tag => 'v' + spec.version.to_s }
  spec.platform = :ios, '16.4'
  spec.swift_version = '6.0'
  spec.static_framework = true
  spec.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
  spec.source_files = '**/*.swift'
  spec.dependency 'ExpoModulesCore'
  spec.dependency 'RoamieBindings', spec.version.to_s
  spec.dependency 'RoamieNativeAudio', spec.version.to_s
end
