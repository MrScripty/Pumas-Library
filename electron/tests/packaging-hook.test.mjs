import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

test('desktop packages embed the notices generated for this build', () => {
  const desktop = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
  const electron = fileURLToPath(new URL('..', import.meta.url));
  const hook = createRequire(import.meta.url)('../build/check-attribution.cjs');
  for (const config of [desktop.build, createRequire(import.meta.url)('../electron-builder.no-inference.cjs')]) {
    const notices = config.extraResources.filter(resource => resource.to === 'THIRD-PARTY-NOTICES.txt');
    assert.equal(notices.length, 1);
    // The beforePack hook validates exactly the collection that is embedded.
    assert.equal(path.resolve(electron, notices[0].from), path.join(hook.attributionDirectory(), 'THIRD-PARTY-NOTICES.txt'));
    assert.equal(config.beforePack, './build/check-attribution.cjs');
  }
});

test('attribution hook accepts Electron Builder beforePack context', () => {
  const result = spawnSync(process.execPath, ['-e', `
    const { createRequire } = require('node:module');
    const builderRequire = createRequire(require.resolve('electron-builder'));
    const { resolveFunction } = builderRequire('app-builder-lib/out/util/resolve');
    const { build } = require('./package.json');
    resolveFunction('commonjs', build.beforePack, 'beforePack', process.cwd())
      .then(hook => hook({ appOutDir: '/tmp/pumas-package', electronPlatformName: 'linux', arch: 'x64' }))
      .catch(error => { console.error(error); process.exitCode = 1; });
  `], { cwd: fileURLToPath(new URL('..', import.meta.url)), encoding: 'utf8' });
  // Packaging passes only with a current generated collection; without one the
  // hook refuses with the command that generates it.
  if (result.status !== 0) assert.match(result.stderr, /run python3 scripts\/release\/generate-notices\.py/);
  assert.doesNotMatch(result.stderr, /is not a function|Cannot find module/);
});

test('packages ship compiled JavaScript without source maps or declarations', () => {
  const desktop = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
  const { files } = desktop.build;
  assert.ok(files.includes('dist/**/*'));
  assert.ok(files.includes('!dist/**/*.map'), 'source maps stay out of packages');
  assert.ok(files.includes('!dist/**/*.d.ts'), 'type declarations stay out of packages');
});

test('packaging config claims no Windows signing identity while signing is disabled', () => {
  const desktop = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
  // CI packages with CSC_IDENTITY_AUTO_DISCOVERY=false, so a publisher name
  // would describe a signature the installer does not carry.
  assert.equal(desktop.build.win.signtoolOptions, undefined);
});
