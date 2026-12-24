#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Run with the mobile package's own TypeScript, including in a clean CI checkout.
import { readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, posix, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = fileURLToPath(import.meta.url);
const root = resolve(dirname(here), '../mobile');
const require = createRequire(join(root, 'package.json'));
const ts = require('typescript');
const packages = new Set(Object.keys(require('./package.json').dependencies));
const allowed = {
  app: ['app', 'navigation', 'bridge', 'design', 'i18n'],
  navigation: ['navigation', 'features', 'bridge', 'design', 'i18n', 'avatar'],
  features: ['features', 'bridge', 'design', 'i18n', 'avatar', 'media'],
  media: ['media', 'bridge', 'design', 'i18n'],
  bridge: ['bridge'],
  avatar: ['avatar', 'design', 'i18n'],
  design: ['design', 'i18n'],
  i18n: ['i18n'],
};

// Chat screens compose the feature. Keep each supporting directory usable
// without importing a screen or reaching across into a sibling workflow.
const chatDependencies = {
  timeline: ['timeline'],
  messages: ['messages', 'timeline'],
  composer: ['composer', 'timeline', 'messages'],
  progress: ['progress', 'timeline', 'messages'],
};

function chatDirectory(path) {
  const [area, feature, directory, file] = path.split('/');
  return area === 'features' && feature === 'chat' && file ? directory : undefined;
}

function translationProblems(file, report) {
  const seen = new Set();
  const parameters = (s) =>
    [...s.matchAll(/\{(\w+)\}/g)]
      .map(([_, name]) => name)
      .sort()
      .join(',');
  function visit(node) {
    if (ts.isPropertyAssignment(node)) {
      const key = node.name.text;
      if (seen.has(key)) report(node, 'duplicate translation');
      seen.add(key);
      const value = node.initializer;
      if (
        !ts.isArrayLiteralExpression(value) ||
        value.elements.length !== 2 ||
        !value.elements.every((entry) => ts.isStringLiteral(entry) && entry.text.trim())
      ) {
        report(node, 'missing translation');
      } else if (parameters(value.elements[0].text) !== parameters(value.elements[1].text)) {
        report(node, 'translation parameters differ');
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(file);
  if (!seen.size) report(file, 'empty translation catalog');
}

function resolveInternal(source, target, paths) {
  const location = target.startsWith('@/')
    ? target.slice(2)
    : target.startsWith('src/')
      ? target.slice(4)
      : posix.join(posix.dirname(source), target);
  const path = posix.normalize(location).replace(/\.(?:js|tsx?)$/, '');
  if (path.endsWith('.json') && paths.has(path)) return path;
  return [path + '.ts', path + '.tsx', path + '/index.ts', path + '/index.tsx'].find((candidate) =>
    paths.has(candidate),
  );
}

function checkStateNames(node, report) {
  if (!ts.isVariableDeclaration(node) || !ts.isArrayBindingPattern(node.name)) return;
  const call = node.initializer;
  if (!call || !ts.isCallExpression(call)) return;
  const name = ts.isPropertyAccessExpression(call.expression) ? call.expression.name : call.expression;
  if (!ts.isIdentifier(name) || name.text !== 'useState') return;
  const [value, setter] = node.name.elements;
  if (!value?.name || !setter?.name || !ts.isIdentifier(value.name)) return;
  const stateName = value.name.text;
  const expected = 'set' + stateName[0].toUpperCase() + stateName.slice(1);
  if (setter.name.text !== expected) report(setter, 'name the state setter ' + expected);
}

function checkTargetSize(node, report) {
  if (
    ts.isPropertyAssignment(node) &&
    ['minWidth', 'minHeight'].includes(node.name.text) &&
    ts.isNumericLiteral(node.initializer) &&
    Number(node.initializer.text) < 48
  ) {
    report(node, 'small touch target');
  }
  ts.forEachChild(node, (child) => checkTargetSize(child, report));
}

function checkPresentation(node, { area, isField, file, report }) {
  if (
    area !== 'design' &&
    ts.isStringLiteralLike(node) &&
    /^(?:#[\da-f]{3,8}$|(?:rgba?|hsla?)\(|white$|black$|transparent$)/i.test(node.text)
  )
    report(node, 'raw color');
  if (
    area !== 'design' &&
    (ts.isPropertyAssignment(node) || ts.isJsxAttribute(node)) &&
    /(?:^color|Color)$/.test(node.name.text) &&
    node.initializer
  ) {
    const value = ts.isJsxExpression(node.initializer)
      ? node.initializer.expression
      : node.initializer;
    if (value && ts.isStringLiteralLike(value)) report(node, 'use a palette color');
  }
  if (area !== 'design' && ts.isPropertyAssignment(node)) {
    const prop = node.name.text;
    if (['fontSize', 'fontFamily', 'fontWeight', 'lineHeight', 'letterSpacing'].includes(prop))
      report(node, 'raw typography');
    if (/^(?:padding|margin|gap|rowGap|columnGap|border\w*Radius)/.test(prop)) {
      const value = node.initializer;
      const numeric = ts.isPrefixUnaryExpression(value) ? value.operand : value;
      if (ts.isNumericLiteral(numeric) && Number(numeric.text) !== 0) report(node, 'raw spacing');
    }
  }

  if (ts.isPropertyAssignment(node)) {
    const prop = node.name.text;
    if (
      /^(?:outline|border\w*(?:Color|Width|Style)|boxShadow|shadowColor)/.test(prop) &&
      (isField || /focus/i.test(node.parent.parent.getText(file)))
    )
      report(node, 'focus cannot add a border');
  }
}

function checkControl(node, { isField, file, report }) {
  if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
    const tag = node.tagName.getText(file);
    if (/^(?:Action|Row|Field)$/.test(tag)) {
      const style = node.attributes.properties.find(
        (prop) => ts.isJsxAttribute(prop) && prop.name.text === 'style',
      );
      if (style) checkTargetSize(style, report);
    }
    if (/(?:^|\.)TextInput$/.test(tag)) {
      if (!isField) report(node, 'use the shared Field');
      // A later spread must not re-enable the system editor or underline.
      const attributes = new Map();
      for (const attribute of node.attributes.properties) {
        if (ts.isJsxSpreadAttribute(attribute)) attributes.clear();
        else attributes.set(attribute.name.getText(file), attribute.initializer);
      }
      const fullscreen = attributes.get('disableFullscreenUI');
      const underline = attributes.get('underlineColorAndroid');
      if (
        !attributes.has('disableFullscreenUI') ||
        (fullscreen &&
          !(
            ts.isJsxExpression(fullscreen) &&
            fullscreen.expression?.kind === ts.SyntaxKind.TrueKeyword
          ))
      ) {
        report(node, 'disable fullscreen editing');
      }
      if (!underline || !ts.isStringLiteral(underline) || underline.text !== 'transparent') {
        report(node, 'hide the Android underline');
      }
    }
  }
}

function inspectFile(path, files, imports, errors) {
  const file = ts.createSourceFile(path, files.get(path), ts.ScriptTarget.Latest, true);
  const [area, feature] = path.split('/');
  const chat = chatDirectory(path);
  const report = (node, message) =>
    errors.push(
      path +
        ':' +
        (1 + file.getLineAndCharacterOfPosition(node.getStart(file)).line) +
        ' ' +
        message,
    );
  const isField = path === 'design/primitives/Field.tsx';
  const context = { area, isField, file, report };
  if (!allowed[area]) report(file, 'unknown directory');
  if (chat && !Object.hasOwn(chatDependencies, chat)) report(file, 'unknown chat directory');
  if (path === 'i18n/messages.ts') translationProblems(file, report);

  function dependency(node, target) {
    if (target.startsWith('.') || target.startsWith('@/') || target.startsWith('src/')) {
      if (path === 'design/BrandMark.tsx' && target === '../../assets/capybara.png') return;
      const resolved = resolveInternal(path, target, files);
      if (!resolved) return report(node, 'import outside source or missing file ' + target);
      imports.add(resolved);
      const [next, other] = resolved.split('/');
      if (
        !allowed[area]?.includes(next) ||
        (area === 'features' && next === area && feature !== other)
      ) {
        report(node, 'illegal dependency ' + resolved);
      } else if (resolved.startsWith('features/chat/')) {
        const targetDirectory = chatDirectory(resolved);
        if (area === 'navigation' && targetDirectory)
          report(node, 'navigate to a chat screen instead of ' + resolved);
        if (
          chat &&
          Object.hasOwn(chatDependencies, chat) &&
          !chatDependencies[chat].includes(targetDirectory)
        )
          report(node, 'illegal chat dependency ' + resolved);
      }
      return;
    }
    const name = target
      .split('/')
      .slice(0, target.startsWith('@') ? 2 : 1)
      .join('/');
    if (!packages.has(name)) report(node, 'use an explicit mobile dependency ' + target);
    if (name === '@luce-ui/bot-avatar' && area !== 'avatar') report(node, 'Luce belongs in avatar');
    if (name === 'lucide-react-native') {
      const typeOnly = ts.isImportDeclaration(node) && node.importClause?.isTypeOnly;
      if (!typeOnly && !/^lucide-react-native\/icons\/[a-z0-9-]+$/.test(target)) {
        report(node, 'import icons individually to keep unused glyphs out of the native bundle');
      }
    } else if (/icon/i.test(target)) {
      report(node, 'use the shared icon family');
    }
    if (
      area !== 'bridge' &&
      /^(?:expo-modules-core|roamie-|react-native\/Libraries|@react-native-async-storage)/.test(
        target,
      )
    ) {
      report(node, 'native bridge bypass');
    }
    if (/\.(?:css|scss|less)$/.test(target)) report(node, 'use design tokens');
  }

  function visit(node) {
    if ((ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) && node.moduleSpecifier) {
      dependency(node, node.moduleSpecifier.text);
    }
    if (
      ts.isImportTypeNode(node) &&
      ts.isLiteralTypeNode(node.argument) &&
      ts.isStringLiteralLike(node.argument.literal)
    ) {
      dependency(node, node.argument.literal.text);
    }
    if (ts.isExternalModuleReference(node) && ts.isStringLiteral(node.expression)) {
      dependency(node, node.expression.text);
    }
    if (
      ts.isCallExpression(node) &&
      (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
        node.expression.getText(file) === 'require')
    ) {
      const value = node.arguments[0];
      if (value && ts.isStringLiteralLike(value)) dependency(node, value.text);
      else report(node, 'unresolved dynamic import');
    }
    if (
      area !== 'bridge' &&
      ts.isIdentifier(node) &&
      /^(?:NativeModules|TurboModuleRegistry|requireNativeModule|requireOptionalNativeModule|requireNativeView|fetch|WebSocket)$/.test(
        node.text,
      )
    ) {
      report(node, 'native bridge bypass');
    }
    checkStateNames(node, report);
    checkPresentation(node, context);
    checkControl(node, context);
    if (ts.isImportDeclaration(node) && node.moduleSpecifier.text === 'react-native') {
      const specifiers = node.importClause?.namedBindings;
      if (node.importClause?.name || (specifiers && ts.isNamespaceImport(specifiers))) {
        report(node, 'use named React Native imports');
      }
      if (specifiers && ts.isNamedImports(specifiers))
        for (const binding of specifiers.elements) {
          const original = (binding.propertyName ?? binding.name).text;
          if (original === 'Modal')
            report(binding, 'use a shared overlay to preserve window focus');
          if (original === 'TextInput' && (!isField || binding.name.text !== original))
            report(binding, 'use the shared Field');
          if (
            area !== 'design' &&
            /^(?:Text|TextInput|Pressable|Touchable.*|Button)$/.test(original)
          )
            report(binding, 'use a shared primitive');
        }
    }
    if (ts.isJsxText(node) && node.getText(file).trim()) report(node, 'untranslated text');
    if (
      ts.isJsxAttribute(node) &&
      /^(?:accessibilityLabel|accessibilityHint|placeholder|title|label|detail|message)$/.test(
        node.name.getText(file),
      )
    ) {
      const value = node.initializer;
      if (
        value &&
        (ts.isStringLiteral(value) ||
          (ts.isJsxExpression(value) &&
            value.expression &&
            ts.isStringLiteralLike(value.expression)))
      )
        report(node, 'untranslated attribute');
    }
    if (
      ts.isJsxExpression(node) &&
      !ts.isJsxAttribute(node.parent) &&
      node.expression &&
      ts.isStringLiteralLike(node.expression) &&
      /[\p{L}]/u.test(node.expression.text)
    )
      report(node, 'untranslated expression');
    ts.forEachChild(node, visit);
  }
  visit(file);
}

export function verifySources(files) {
  const errors = [];
  const edges = new Map();
  for (const path of files.keys()) {
    edges.set(path, new Set());
    inspectFile(path, files, edges.get(path), errors);
  }
  const finished = new Set();
  const stack = [];
  function visit(path) {
    if (finished.has(path)) return;
    if (stack.includes(path)) {
      errors.push('import cycle ' + stack.slice(stack.indexOf(path)).concat(path).join(' -> '));
      return;
    }
    stack.push(path);
    for (const target of edges.get(path)) visit(target);
    stack.pop();
    finished.add(path);
  }
  for (const path of files.keys()) visit(path);
  return errors;
}

if (process.argv[1] && resolve(process.argv[1]) === here) {
  const directory = join(root, 'src');
  const paths = readdirSync(directory, { recursive: true })
    .filter((path) => /\.(tsx?|json)$/.test(path))
    .sort();
  const files = new Map(
    paths.map((path) => [
      relative(directory, join(directory, path)).replaceAll('\\', '/'),
      readFileSync(join(directory, path), 'utf8'),
    ]),
  );
  const errors = verifySources(files);
  const sharedCatalog = resolve(root, '../../../extensions/ui/client/messages.ts');
  const answers = ts.createSourceFile(sharedCatalog, readFileSync(sharedCatalog, 'utf8'), ts.ScriptTarget.Latest, true);
  translationProblems(answers, (node, message) => {
    const { line } = answers.getLineAndCharacterOfPosition(node.getStart(answers));
    errors.push('extensions/ui/client/messages.ts:' + (line + 1) + ' ' + message);
  });
  if (!files.has('i18n/messages.ts')) errors.push('missing translation catalog');
  if (errors.length) {
    console.error(errors.join('\n'));
    process.exitCode = 1;
  } else {
    console.log('Roamie UI boundaries verified in ' + files.size + ' files.');
  }
}
