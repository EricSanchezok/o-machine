# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

Pod::Spec.new do |spec|
  spec.name = 'RoamieBindings'
  spec.module_name = 'o_machine_roamie_ffi'
  spec.version = '0.1.1'
  spec.summary = 'Roamie generated UniFFI bindings and Rust mobile library.'
  spec.author = 'O-Machine contributors'
  spec.homepage = 'https://github.com/EricSanchezok/o-machine'
  spec.license = { :type => 'MPL-2.0' }
  spec.source = { :git => spec.homepage + '.git', :tag => 'v' + spec.version.to_s }
  spec.platform = :ios, '16.4'
  spec.swift_version = '6.0'
  spec.static_framework = true
  spec.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
  spec.source_files = 'bindings/o_machine_roamie_ffi.swift'
  spec.vendored_frameworks = 'RoamieCore.xcframework'
  spec.frameworks = 'CoreFoundation', 'Security', 'SystemConfiguration'
  spec.libraries = 'c++', 'resolv', 'z'
end
