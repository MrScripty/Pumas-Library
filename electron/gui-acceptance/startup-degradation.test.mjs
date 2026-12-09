/**
 * SF-08: the startup degradation workflow in a real desktop run. The backend
 * decides what is degraded and why; the window shows that reason. See
 * harness.mjs for the inputs and isolation.
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { after, before, describe, test } from 'node:test';
import {
  acceptanceInputs,
  assertRevealBarrier,
  createLibraryRoot,
  createScratch,
  launchScenario,
} from './harness.mjs';

const inputs = acceptanceInputs();
let scratch;

before(() => {
  scratch = createScratch('degradation');
});

after(() => {
  scratch?.dispose();
});

describe(`startup degradation (${inputs.variant} renderer)`, () => {
  test('a degraded subsystem keeps the library open and shows the backend reason', async () => {
    // Saved download state with a field this version does not know, as a
    // newer Pumas would write it. The backend refuses download changes and
    // reports why; everything else stays available.
    const root = createLibraryRoot(scratch.path('degraded-library'));
    fs.mkdirSync(path.join(root, 'launcher-data'), { recursive: true });
    fs.writeFileSync(path.join(root, 'launcher-data', 'downloads.json'), JSON.stringify({
      schema_version: 7,
      acquisitions: {},
      consumer_receipts: {},
      admission_attempts: {},
      downloads: [{ written_by_a_newer_pumas: true }],
      lifecycle_quarantines: {},
      queue_admissions: {},
      recovery_revocations: {},
      released_queue_admissions: {},
    }));
    const run = await launchScenario(scratch, 'degraded-downloads', inputs, { launcherRoot: root });
    try {
      const page = await run.revealedPage();
      assertRevealBarrier(run.probe(), { commit: 'ready', heading: 'Library' });
      const notice = page.getByText(/Downloads are disabled because saved download state could not be read/);
      await notice.waitFor();
      assert.match(await notice.innerText(), /The library, models and inference are available/);
      await page.getByRole('heading', { name: 'Library', level: 1, exact: true }).waitFor();
    } finally {
      await run.close();
    }
  });

  test('a backend that cannot open the library is shown with its reason, not a guess', async () => {
    // launcher-data is a file, so the backend cannot open its stores.
    const root = createLibraryRoot(scratch.path('blocked-library'));
    fs.writeFileSync(path.join(root, 'launcher-data'), 'not a directory');
    const run = await launchScenario(scratch, 'backend-refused', inputs, { launcherRoot: root });
    try {
      const page = await run.revealedPage();
      assertRevealBarrier(run.probe(), { commit: 'recovery-required', heading: 'Library could not start' });
      const status = await page.getByRole('status').first().innerText();
      // The backend's own wording differs by platform; both name the store.
      assert.match(status, /Pumas Library could not open this library: .*launcher-data/);
      assert.doesNotMatch(status, /Another app may already be using it/);
      assert.match(status, /correct the environment launch input/);
      assert.equal(await page.getByRole('heading', { name: 'Library', level: 1, exact: true }).count(), 0);
    } finally {
      await run.close();
    }
  });

  test('a backend that never becomes ready ends startup with that reason, before the watchdog', async () => {
    const root = createLibraryRoot(scratch.path('hung-library'));
    const run = await launchScenario(scratch, 'backend-never-ready', inputs, {
      launcherRoot: root,
      faults: ['backend-never-ready'],
    });
    try {
      const page = await run.revealedPage();
      const events = run.probe();
      assertRevealBarrier(events, { commit: 'recovery-required', heading: 'Library could not start' });
      assert.equal(events.some((event) => event.event === 'visibility-timeout-sent'), false,
        'the presentation watchdog preempted the backend deadline');
      const status = await page.getByRole('status').first().innerText();
      assert.match(status, /The library backend did not finish starting within 30 seconds/);
      assert.doesNotMatch(status, /Another app may already be using it/);
    } finally {
      await run.close();
    }
  });
});
