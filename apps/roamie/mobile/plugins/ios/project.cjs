// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

const { basename } = require('node:path');
const { extensions, usage } = require('./targets.cjs');
const unquote = (value) => String(value).replace(/^"|"$/g, '');
const entries = (objects) =>
  Object.entries(objects || {}).filter(([id]) => !id.endsWith('_comment'));

// The same Swift file can be a source for several targets. Share its file
// reference, but keep each target's build membership separate.
function configureProject(project, config) {
  const objects = project.hash.project.objects;
  const root = project.getFirstProject().firstProject;
  const app = project.getFirstTarget().firstTarget;
  if (unquote(app.name) !== 'Roamie') throw new Error('Unexpected Expo application target');
  objects.PBXTargetDependency ??= {};
  objects.PBXContainerItemProxy ??= {};
  objects.PBXVariantGroup ??= {};

  function insert(record, label) {
    const id = project.generateUuid();
    const section = objects[record.isa];
    section[id] = record;
    section[`${id}_comment`] = label;
    return id;
  }
  const label = 'Roamie System';
  let group = entries(objects.PBXGroup).find(([, item]) => unquote(item.name) === label)?.[1];
  if (!group) {
    group = { isa: 'PBXGroup', name: JSON.stringify(label), sourceTree: '"<group>"', children: [] };
    const id = insert(group, label);
    objects.PBXGroup[root.mainGroup].children.push({ value: id, comment: label });
  }

  function reference(path, type, displayName) {
    const prior = entries(objects.PBXFileReference).find(
      ([, file]) => file.sourceTree === 'SOURCE_ROOT' && unquote(file.path) === path,
    );
    if (prior) return prior[0];
    const name = displayName || basename(path);
    const id = insert(
      {
        isa: 'PBXFileReference',
        path: JSON.stringify(path),
        name: JSON.stringify(name),
        sourceTree: 'SOURCE_ROOT',
        lastKnownFileType: type,
      },
      name,
    );
    if (!displayName) group.children.push({ value: id, comment: name });
    return id;
  }

  function phase(id, isa, name) {
    const record = objects.PBXNativeTarget[id].buildPhases.find(
      ({ value }) => objects[isa]?.[value],
    );
    if (record) return objects[isa][record.value];
    const { uuid } = project.addBuildPhase([], isa, name, id);
    return objects[isa][uuid];
  }
  function addFile(phase, ref, name) {
    if (phase.files.some(({ value }) => objects.PBXBuildFile[value].fileRef === ref)) return;
    const value = insert({ isa: 'PBXBuildFile', fileRef: ref, fileRef_comment: name }, name);
    phase.files.push({ value, comment: name });
  }

  const resources = phase(project.getFirstTarget().uuid, 'PBXResourcesBuildPhase', 'Resources');
  const strings = 'InfoPlist.strings';
  let variant = entries(objects.PBXVariantGroup).find(
    ([, item]) => unquote(item.name) === strings,
  )?.[0];
  if (!variant) {
    variant = insert(
      { isa: 'PBXVariantGroup', children: [], name: strings, sourceTree: '"<group>"' },
      strings,
    );
    group.children.push({ value: variant, comment: strings });
  }
  objects.PBXVariantGroup[variant].children = Object.keys(usage).map((locale) => {
    if (!root.knownRegions.some((item) => unquote(item) === locale))
      root.knownRegions.push(JSON.stringify(locale));
    const value = reference(`Roamie/${locale}.lproj/${strings}`, 'text.plist.strings', locale);
    return { value, comment: locale };
  });
  addFile(resources, variant, strings);
  addFile(
    resources,
    reference('Roamie/PrivacyInfo.xcprivacy', 'text.xml'),
    'PrivacyInfo.xcprivacy',
  );

  for (const { name, suffix, sources } of extensions) {
    const bundle = `${config.ios.bundleIdentifier}.${suffix}`;
    const id =
      entries(objects.PBXNativeTarget).find(([, item]) => unquote(item.name) === name)?.[0] ??
      project.addTarget(name, 'app_extension', name, bundle).uuid;
    const target = objects.PBXNativeTarget[id];
    const list = objects.XCConfigurationList[target.buildConfigurationList];
    for (const { value } of list.buildConfigurations) {
      const settings = objects.XCBuildConfiguration[value].buildSettings;
      Object.assign(settings, {
        APPLICATION_EXTENSION_API_ONLY: 'YES',
        CODE_SIGN_ENTITLEMENTS: `${name}/${name}.entitlements`,
        CODE_SIGN_STYLE: 'Automatic',
        CURRENT_PROJECT_VERSION: config.ios.buildNumber ?? '1',
        INFOPLIST_FILE: `${name}/Info.plist`,
        IPHONEOS_DEPLOYMENT_TARGET: '16.4',
        MARKETING_VERSION: config.version,
        PRODUCT_BUNDLE_IDENTIFIER: bundle,
        SKIP_INSTALL: 'YES',
        SWIFT_VERSION: '6.0',
        TARGETED_DEVICE_FAMILY: '"1,2"',
      });
      if (config.ios.appleTeamId) settings.DEVELOPMENT_TEAM = config.ios.appleTeamId;
    }
    const compilation = phase(id, 'PBXSourcesBuildPhase', 'Sources');
    for (const path of sources)
      addFile(compilation, reference(path, 'sourcecode.swift'), basename(path));
    phase(id, 'PBXFrameworksBuildPhase', 'Frameworks');
    const privacy = reference(`${name}/PrivacyInfo.xcprivacy`, 'text.xml');
    addFile(phase(id, 'PBXResourcesBuildPhase', 'Resources'), privacy, 'PrivacyInfo.xcprivacy');
    reference(`${name}/Info.plist`, 'text.plist.xml');
    reference(`${name}/${name}.entitlements`, 'text.plist.entitlements');
  }

  // node-xcode creates an extra empty Copy Files phase for each additional
  // app extension. Consolidate just the PlugIns phases it owns. Embedding
  // precedes script phases which read or sign the assembled app.
  embedExtensions(objects, app);
}

function embedExtensions(objects, app) {
  const copies = objects.PBXCopyFilesBuildPhase;
  const phases = app.buildPhases.filter(
    ({ value }) => Number(copies?.[value]?.dstSubfolderSpec) === 13,
  );
  if (!phases.length) throw new Error('Missing app extension embedding phase');
  const [first, ...extra] = phases;
  const embed = copies[first.value];
  for (const { value } of extra) {
    embed.files.push(...copies[value].files);
    delete copies[value];
    delete copies[`${value}_comment`];
  }
  const productRefs = new Set(embed.files.map(({ value }) => objects.PBXBuildFile[value].fileRef));
  if (productRefs.size !== embed.files.length)
    throw new Error('Duplicate embedded extension product');
  for (const file of embed.files) {
    objects.PBXBuildFile[file.value].settings = { ATTRIBUTES: ['RemoveHeadersOnCopy'] };
  }
  const label = 'Embed App Extensions';
  embed.name = JSON.stringify(label);
  first.comment = label;
  copies[`${first.value}_comment`] = label;
  const rest = app.buildPhases.filter((phase) => !phases.includes(phase));
  const index = rest.findIndex(({ value }) => objects.PBXShellScriptBuildPhase?.[value]);
  rest.splice(index < 0 ? rest.length : index, 0, first);
  app.buildPhases = rest;
}

module.exports = { configureProject };
