import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const require = createRequire(import.meta.url);
const plan = JSON.parse(fs.readFileSync(path.join(root, 'scripts/release/artifact-plan.json'), 'utf8'));
const version = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')).version;
const config = require('../../electron/electron-builder.no-inference.cjs');

function planFilename(id) {
  const artifact = plan.artifacts.find(entry => entry.id === id);
  assert.ok(artifact, `artifact plan is missing ${id}`);
  return artifact.filename.replaceAll('{version}', version);
}

test('no-inference packaging config matches the artifact plan', () => {
  assert.equal(config.appId, 'com.pumas.library.no-inference');
  assert.equal(
    config.appImage.artifactName.replaceAll('${version}', version).replaceAll('${ext}', 'AppImage'),
    planFilename('desktop-linux-appimage-no-inference'),
  );
  assert.equal(
    config.deb.artifactName.replaceAll('${version}', version).replaceAll('${ext}', 'deb'),
    planFilename('desktop-linux-deb-no-inference'),
  );
  assert.equal(
    config.nsis.artifactName.replaceAll('${version}', version).replaceAll('${ext}', 'exe'),
    planFilename('desktop-windows-nsis-no-inference'),
  );
  assert.equal(
    config.portable.artifactName.replaceAll('${version}', version).replaceAll('${ext}', 'exe'),
    planFilename('desktop-windows-portable-no-inference'),
  );
  assert.equal(
    config.dmg.artifactName.replaceAll('${version}', version).replaceAll('${ext}', 'dmg'),
    planFilename('desktop-macos-dmg-no-inference'),
  );
  // The variant reuses the full packaging contract, not a fork of it.
  const base = require('../../electron/package.json').build;
  assert.equal(config.productName, base.productName);
  assert.equal(config.beforePack, base.beforePack);
  assert.deepEqual(config.files, base.files);
  assert.deepEqual(
    config.extraResources.filter(resource => resource.from !== 'resources/bin'),
    base.extraResources.filter(resource => resource.from !== 'resources/bin'),
  );
  assert.deepEqual(config.extraResources.find(resource => resource.from === 'resources/bin').filter,
    ['pumas-rpc', 'pumas-rpc.exe']);
  // No runtime is packaged: Pumas installs ONNX Runtime, llama.cpp and Torch
  // through its version manager. The backend binary is the only native resource.
  const full = base.extraResources.find(resource => resource.from === 'resources/bin').filter;
  assert.deepEqual(full, ['pumas-rpc', 'pumas-rpc.exe']);
  for (const resource of [...base.extraResources, ...config.extraResources]) {
    assert.doesNotMatch(JSON.stringify(resource), /onnxruntime|llama|ggml|torch/i);
  }
});

test('full packaging config matches the artifact plan', () => {
  const base = require('../../electron/package.json').build;
  const expanded = (section, ext) => base[section].artifactName
    .replaceAll('${version}', version).replaceAll('${ext}', ext);
  assert.equal(expanded('appImage', 'AppImage'), planFilename('desktop-linux-appimage'));
  assert.equal(expanded('deb', 'deb'), planFilename('desktop-linux-deb'));
  assert.equal(expanded('nsis', 'exe'), planFilename('desktop-windows-nsis'));
  assert.equal(expanded('portable', 'exe'), planFilename('desktop-windows-portable'));
  assert.equal(expanded('dmg', 'dmg'), planFilename('desktop-macos-dmg'));
});
