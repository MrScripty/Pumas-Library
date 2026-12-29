import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import path from 'node:path';
import test from 'node:test';

const require = createRequire(import.meta.url);
const {
  argumentsForLibraryVolume,
  libraryVolumeFolder,
  requestedLibraryVolume,
  startWithLibraryVolume,
} = require('../dist/library-volume.js');
const { BackendStartupError } = require('../dist/backend-startup.js');

const DRIVE = path.resolve('/media/second drive');

test('a volume is asked for in the arguments of the next start only', () => {
  const now = ['.', '--dev'];
  const next = argumentsForLibraryVolume(now, DRIVE);
  assert.deepEqual(next, ['.', '--dev', `--library-volume=${DRIVE}`]);
  assert.equal(requestedLibraryVolume(next), DRIVE);
  assert.deepEqual(argumentsForLibraryVolume(next, null), now);
  assert.equal(requestedLibraryVolume(argumentsForLibraryVolume(next, path.resolve('/other'))), path.resolve('/other'));
  assert.equal(requestedLibraryVolume(now), null);
});

test('only an absolute folder is a volume', () => {
  for (const wrong of ['', 'relative', `${DRIVE}\0`, 'x'.repeat(5000), 7, null, undefined, {}]) {
    assert.equal(libraryVolumeFolder(wrong), null);
  }
  assert.equal(requestedLibraryVolume(['--library-volume=relative']), null);
});

function bridge(volume, failures = []) {
  const calls = [];
  return {
    calls,
    getLibraryVolume: () => volume,
    start: async () => {
      calls.push('start');
      const failure = failures.shift();
      if (failure) throw failure;
    },
    stop: async () => {
      calls.push('stop');
      throw new Error('Backend exited with code=1');
    },
    openOwnLibrary: () => { calls.push('own'); },
  };
}

test('a volume that is refused opens the selected library and says why', async () => {
  const opened = bridge(DRIVE);
  assert.deepEqual(await startWithLibraryVolume(opened, () => false), { libraryVolume: DRIVE });
  assert.deepEqual(await startWithLibraryVolume(bridge(null), () => false), {});

  const refused = bridge(DRIVE, [new BackendStartupError('backend-unavailable', 'another Pumas is using it')]);
  assert.deepEqual(await startWithLibraryVolume(refused, () => false), {
    libraryVolumeRefused: 'another Pumas is using it',
  });
  assert.deepEqual(refused.calls, ['start', 'stop', 'own', 'start']);
});

test('what is not about the volume stays a failed start', async () => {
  const failed = (reason) => new BackendStartupError(reason, 'x');
  const cases = [
    [null, failed('backend-unavailable'), false],
    [DRIVE, failed('migration-required'), false],
    [DRIVE, failed('stale-instance'), false],
    [DRIVE, failed('backend-unavailable'), true],
    [DRIVE, new Error('stopping'), false],
  ];
  for (const [volume, failure, closing] of cases) {
    const once = bridge(volume, [failure]);
    await assert.rejects(startWithLibraryVolume(once, () => closing), (error) => error === failure);
    assert.deepEqual(once.calls, ['start']);
  }
});
