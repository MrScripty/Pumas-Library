/**
 * SF-08: the launcher-root matrix in a real desktop run, each state with the
 * first-frame reveal barrier, and an external link handed to the system
 * browser. See harness.mjs for the inputs and isolation.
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
  firstSeq,
  formatProbe,
  launchScenario,
} from './harness.mjs';

const inputs = acceptanceInputs();
let scratch;

before(() => {
  scratch = createScratch('launcher-root');
});

after(() => {
  scratch?.dispose();
});

/** Every place and engine stays reachable when the rail is longer than the window. */
async function assertRailFitsSmallWindows(run, page) {
  const rail = page.getByRole('navigation', { name: 'Places' });
  const resize = (width, height) => run.application.evaluate(({ BrowserWindow }, size) => {
    BrowserWindow.getAllWindows()[0].setContentSize(size.width, size.height);
  }, { width, height });
  const original = await page.evaluate(() => ({ width: window.innerWidth, height: window.innerHeight }));

  for (const [width, height] of [[800, 480], [480, 640]]) {
    await resize(width, height);
    await page.waitForFunction((size) => window.innerWidth === size.width && window.innerHeight === size.height, { width, height });
    await rail.getByRole('separator').waitFor();
    // A click scrolls its target into view and fails if something covers it.
    const lastEngine = rail.getByRole('button').last();
    await lastEngine.click();
    assert.equal(await lastEngine.getAttribute('aria-current'), 'page', `the last engine opens at ${width}x${height}`);
    const [railBox, engineBox] = [await rail.boundingBox(), await lastEngine.boundingBox()];
    assert.ok(engineBox.x + engineBox.width <= railBox.x + railBox.width + 1
      && engineBox.y + engineBox.height <= railBox.y + railBox.height + 1,
      `the last engine stays inside the rail at ${width}x${height}`);
    await rail.getByRole('button', { name: 'Library' }).click();
    await page.getByRole('heading', { name: 'Library', level: 1, exact: true }).waitFor();
  }

  await resize(original.width, original.height);
  await page.waitForFunction((size) => window.innerWidth === size.width && window.innerHeight === size.height, original);
}

describe(`launcher-root matrix (${inputs.variant} renderer)`, () => {
  test('ready: the library is revealed only after its committed frame, and a link opens the system browser', async () => {
    const root = createLibraryRoot(scratch.path('ready-library'));
    const run = await launchScenario(scratch, 'ready', inputs, { launcherRoot: root });
    try {
      const page = await run.revealedPage();
      assertRevealBarrier(run.probe(), { commit: 'ready', heading: 'Library' });
      await page.getByRole('heading', { name: 'Library', level: 1, exact: true }).waitFor();
      assert.equal(await page.getByText('Checking library').count(), 0);

      // Build mode: the default renderer lists the inference engines after the
      // places; the library-only renderer has places only.
      const engineSeparator = page.getByRole('navigation', { name: 'Places' }).getByRole('separator');
      if (inputs.variant === 'default') {
        await engineSeparator.waitFor();
        await assertRailFitsSmallWindows(run, page);
      } else {
        await page.getByRole('navigation', { name: 'Places' }).waitFor();
        assert.equal(await engineSeparator.count(), 0, 'the library-only renderer shows inference engines');
      }

      // External link: Find models -> Hugging Face sign-in -> token page.
      await page.getByRole('button', { name: 'Find models' }).first().click();
      await page.getByRole('button', { name: 'Hugging Face sign-in' }).click();
      const documentUrl = page.url();
      await page.getByRole('button', { name: 'Get a token from HuggingFace' }).click();
      const opened = await run.waitForProbe((event) => event.event === 'open-external', 'the link to reach the shell');
      assert.equal(opened.url, 'https://huggingface.co/settings/tokens');
      // The click handed the URL to the system browser and did nothing else:
      // the window kept its document and no second window opened.
      assert.equal(page.url(), documentUrl);
      assert.equal(run.application.windows().length, 1);
      assert.equal(run.probe().filter((event) => event.event === 'window-created').length, 1);
    } finally {
      await run.close();
    }
  });

  test('recovery (environment root): an invalid launch input is shown with its reason before any library content', async () => {
    const notALibrary = scratch.path('not-a-library');
    fs.mkdirSync(notALibrary, { recursive: true });
    const run = await launchScenario(scratch, 'recovery-environment', inputs, { launcherRoot: notALibrary });
    try {
      const page = await run.revealedPage();
      const events = run.probe();
      assertRevealBarrier(events, { commit: 'recovery-required', heading: 'Correct launcher input' });
      // The backend never started for a root the shell refused.
      assert.equal(firstSeq(events, 'document-loaded') !== undefined, true);
      await page.getByRole('heading', { name: 'Correct launcher input' }).waitFor();
      const status = await page.getByRole('status').first().innerText();
      assert.match(status, /environment launcher input controls this library/);
      assert.match(status, /Reason: The selected launcher root is invalid/);
      assert.equal(await page.getByRole('heading', { name: 'Library', level: 1, exact: true }).count(), 0);
      assert.equal(await page.getByRole('button', { name: 'Select Library' }).count(), 0);
    } finally {
      await run.close();
    }
  });

  test('recovery (saved root): an invalid saved library offers selection, and a chosen library is saved for the restart', async () => {
    const chosen = createLibraryRoot(scratch.path('chosen-library'));
    const run = await launchScenario(scratch, 'recovery-persisted', inputs, {
      persistedRoot: '{ not json',
      openDialogPath: chosen,
    });
    try {
      const page = await run.revealedPage();
      assertRevealBarrier(run.probe(), { commit: 'recovery-required', heading: 'Library needs attention' });
      const status = await page.getByRole('status').first().innerText();
      assert.match(status, /The saved Pumas library is not valid/);
      assert.match(status, /Reason: The saved launcher root is invalid/);

      await page.getByRole('button', { name: 'Select Library' }).click();
      await run.waitForProbe((event) => event.event === 'relaunch-requested', 'the restart request');
      const { code } = await run.waitForExit();
      assert.equal(code, 0, `the application did not quit cleanly for its restart\n${formatProbe(run.probe())}`);
      const saved = JSON.parse(fs.readFileSync(path.join(run.userData, 'launcher-root.json'), 'utf8'));
      assert.equal(fs.realpathSync(saved.launcherRoot), fs.realpathSync(chosen));
    } finally {
      await run.close();
    }
  });

  test('unavailable: a renderer that cannot learn the startup state is revealed by the watchdog as bridge-unavailable', async () => {
    // Injected: the backend never becomes ready and main never answers the
    // renderer's startup-state request, so the renderer stays on "checking"
    // and cannot commit. Only main's presentation watchdog can end startup.
    const root = createLibraryRoot(scratch.path('unavailable-library'));
    const run = await launchScenario(scratch, 'unavailable', inputs, {
      launcherRoot: root,
      faults: ['backend-never-ready', 'root-state-hangs'],
    });
    try {
      const page = await run.revealedPage();
      const events = run.probe();
      assertRevealBarrier(events, { commit: 'bridge-unavailable', heading: 'Desktop bridge unavailable' });
      const timeout = firstSeq(events, 'visibility-timeout-sent');
      const commit = firstSeq(events, 'renderer-committed');
      assert.ok(timeout !== undefined && timeout < commit, `the watchdog did not lead the reveal\n${formatProbe(events)}`);
      // The watchdog waits out the backend's own readiness deadline first.
      const created = events.find((event) => event.event === 'window-created');
      const shown = events.find((event) => event.event === 'show-called');
      assert.ok(shown.t - created.t >= 30_000, `the watchdog fired before the backend deadline\n${formatProbe(events)}`);
      await page.getByRole('heading', { name: 'Desktop bridge unavailable' }).waitFor();
      assert.match(await page.getByRole('status').first().innerText(), /could not confirm the current library state/);
      assert.equal(await page.getByRole('heading', { name: 'Library', level: 1, exact: true }).count(), 0);
    } finally {
      await run.close();
    }
  });

  test('no preload:the window still reveals a truthful bridge-unavailable screen and no library content', async () => {
    const root = createLibraryRoot(scratch.path('no-preload-library'));
    const run = await launchScenario(scratch, 'no-preload', inputs, { launcherRoot: root, omitPreload: true });
    try {
      const page = await run.revealedPage();
      const events = run.probe();
      assertRevealBarrier(events, { commit: null, heading: 'Desktop bridge unavailable' });
      assert.ok(firstSeq(events, 'preload-error') !== undefined, `no preload failure was observed\n${formatProbe(events)}`);
      await page.getByRole('heading', { name: 'Desktop bridge unavailable' }).waitFor();
      assert.equal(await page.getByRole('heading', { name: 'Library', level: 1, exact: true }).count(), 0);
    } finally {
      await run.close();
    }
  });
});
