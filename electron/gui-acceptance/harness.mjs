/**
 * Real-run GUI acceptance harness.
 *
 * Each scenario launches the built desktop entry (electron/dist with the built
 * renderer beside it, as `./launcher.sh --run` does) with Playwright for
 * Electron, against a real `pumas-rpc` and a scratch library. Nothing runs
 * against the operator's own library, settings or registry: every launch gets
 * its own Electron user-data directory, home and XDG directories, and an
 * explicit or persisted launcher root inside one scratch directory that the
 * harness deletes afterwards.
 *
 * Inputs (all required; a missing input fails the run, it never skips):
 * - PUMAS_GUI_ACCEPTANCE_BACKEND: the pumas-rpc executable to run.
 * - PUMAS_GUI_ACCEPTANCE_RENDERER: the built renderer directory
 *   (frontend/dist, or a library-only build).
 * - PUMAS_GUI_ACCEPTANCE_VARIANT: `default` or `library-only`, the build mode
 *   of that renderer.
 * Optional:
 * - PUMAS_GUI_ACCEPTANCE_EVIDENCE: a directory that keeps each scenario's
 *   probe log, Electron log and screenshot.
 *
 * On Linux the run needs an X display of its own (CI runs it under
 * xvfb-run); the harness refuses to use a Wayland session.
 */
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const { _electron } = require('playwright-core');
const electronExecutable = require('electron');

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ELECTRON_DIR = path.resolve(HERE, '..');
const PROBE = path.join(HERE, 'main-probe.cjs');
const VARIANTS = new Set(['default', 'library-only']);

/** How long one launch may take to reveal its first window. */
export const REVEAL_TIMEOUT_MS = 60_000;

export function acceptanceInputs() {
  const backend = process.env.PUMAS_GUI_ACCEPTANCE_BACKEND;
  const renderer = process.env.PUMAS_GUI_ACCEPTANCE_RENDERER;
  const variant = process.env.PUMAS_GUI_ACCEPTANCE_VARIANT;
  assert.ok(backend && fs.statSync(backend, { throwIfNoEntry: false })?.isFile(),
    'PUMAS_GUI_ACCEPTANCE_BACKEND must name the pumas-rpc executable to run');
  assert.ok(renderer && fs.existsSync(path.join(renderer, 'index.html')),
    'PUMAS_GUI_ACCEPTANCE_RENDERER must name a built renderer directory');
  assert.ok(VARIANTS.has(variant ?? ''),
    'PUMAS_GUI_ACCEPTANCE_VARIANT must be default or library-only');
  assert.ok(fs.existsSync(path.join(ELECTRON_DIR, 'dist', 'main.js')),
    'electron/dist is missing; run `pnpm --dir electron build` first');
  if (process.platform === 'linux') {
    assert.ok(process.env.DISPLAY, 'Linux runs need an X display (run under xvfb-run)');
  }
  return { backend: path.resolve(backend), renderer: path.resolve(renderer), variant };
}

/** One scratch directory per test file; removed by `dispose()`. */
export function createScratch(name) {
  const base = process.env.RUNNER_TEMP || os.tmpdir();
  const directory = fs.mkdtempSync(path.join(base, `pumas-gui-${name}-`));
  return {
    directory,
    path: (...parts) => path.join(directory, ...parts),
    dispose: () => fs.rmSync(directory, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }),
  };
}

/** A directory that is a launcher root: it has shared-resources/models. */
export function createLibraryRoot(directory) {
  fs.mkdirSync(path.join(directory, 'shared-resources', 'models'), { recursive: true });
  return directory;
}

/**
 * Lay out the built entry the way the source checkout does
 * (`<root>/electron/dist/main.js` loads `<root>/frontend/dist/index.html`)
 * with the chosen renderer, so both build modes run through the same main.
 */
function stageBuiltEntry(directory, renderer, { omitPreload }) {
  const appRoot = path.join(directory, 'app');
  const electronRoot = path.join(appRoot, 'electron');
  fs.mkdirSync(electronRoot, { recursive: true });
  fs.copyFileSync(path.join(ELECTRON_DIR, 'package.json'), path.join(electronRoot, 'package.json'));
  fs.cpSync(path.join(ELECTRON_DIR, 'dist'), path.join(electronRoot, 'dist'), {
    recursive: true,
    filter: (source) => !(omitPreload && path.basename(source) === 'preload.js'),
  });
  fs.cpSync(path.join(ELECTRON_DIR, 'build', 'icons'), path.join(electronRoot, 'build', 'icons'), { recursive: true });
  fs.symlinkSync(path.join(ELECTRON_DIR, 'node_modules'), path.join(electronRoot, 'node_modules'), 'junction');
  fs.cpSync(renderer, path.join(appRoot, 'frontend', 'dist'), { recursive: true });
  return electronRoot;
}

/** The launch environment: the caller's, minus Pumas inputs, with isolated homes. */
function isolatedEnvironment(directory, extra) {
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (key.startsWith('PUMAS_') || key === 'ELECTRON_RUN_AS_NODE') {
      delete env[key];
    }
  }
  // The backend reads saved tokens from the OS keychain: never the
  // caller's tokens, and on Linux no Secret Service (an unlock prompt would
  // follow the session bus to the real display, not the Xvfb one).
  for (const key of ['HF_TOKEN', 'HUGGING_FACE_HUB_TOKEN', 'HUGGINGFACE_HUB_TOKEN']) {
    delete env[key];
  }
  const home = path.join(directory, 'home');
  fs.mkdirSync(home, { recursive: true });
  // The Hugging Face CLI login is looked up through these first.
  env.HF_HOME = path.join(home, 'huggingface');
  env.HF_TOKEN_PATH = path.join(home, 'huggingface', 'token');
  if (process.platform === 'win32') {
    env.APPDATA = path.join(home, 'AppData', 'Roaming');
    env.LOCALAPPDATA = path.join(home, 'AppData', 'Local');
    fs.mkdirSync(env.APPDATA, { recursive: true });
    fs.mkdirSync(env.LOCALAPPDATA, { recursive: true });
  } else {
    env.HOME = home;
  }
  if (process.platform === 'linux') {
    env.XDG_CONFIG_HOME = path.join(home, '.config');
    env.XDG_CACHE_HOME = path.join(home, '.cache');
    env.XDG_DATA_HOME = path.join(home, '.local', 'share');
    // The shell picks Wayland only from the session type; the run uses the X
    // display it was given.
    env.XDG_SESSION_TYPE = 'x11';
    delete env.WAYLAND_DISPLAY;
    env.DBUS_SESSION_BUS_ADDRESS = 'unix:path=/nonexistent/pumas-gui-acceptance-bus';
  }
  return { ...env, ...extra };
}

/**
 * Launch the built desktop entry for one scenario.
 *
 * options.launcherRoot: value for PUMAS_LAUNCHER_ROOT (omit for none).
 * options.persistedRoot: a launcher-root.json body written into user data first.
 * options.omitPreload: stage the entry without dist/preload.js.
 * options.openDialogPath: what the stubbed directory chooser returns.
 * options.faults: faults for main-probe.cjs to inject (see there).
 */
export async function launchScenario(scratch, name, inputs, options = {}) {
  const directory = scratch.path(name);
  fs.mkdirSync(directory, { recursive: true });
  const userData = path.join(directory, 'user-data');
  fs.mkdirSync(userData, { recursive: true });
  if (options.persistedRoot !== undefined) {
    fs.writeFileSync(path.join(userData, 'launcher-root.json'), options.persistedRoot);
  }
  const appDir = stageBuiltEntry(directory, inputs.renderer, { omitPreload: Boolean(options.omitPreload) });
  const probeLog = path.join(directory, 'probe.jsonl');
  const extra = {
    PUMAS_GUI_ACCEPTANCE_PROBE_LOG: probeLog,
    PUMAS_RPC_BINARY: inputs.backend,
    // The backend finds its library registry through the platform's known
    // config folder, which on Windows ignores APPDATA; name it explicitly so
    // no run touches the user's registry.
    PUMAS_REGISTRY_DB_PATH: path.join(directory, 'registry.db'),
    // Nor does it look at, or mark, a drive of this computer.
    PUMAS_VOLUME_ROOTS: '',
  };
  if (options.launcherRoot !== undefined) extra.PUMAS_LAUNCHER_ROOT = options.launcherRoot;
  if (options.openDialogPath !== undefined) extra.PUMAS_GUI_ACCEPTANCE_OPEN_DIALOG_PATH = options.openDialogPath;
  if (options.faults !== undefined) extra.PUMAS_GUI_ACCEPTANCE_FAULT = options.faults.join(',');

  const electronLog = fs.openSync(path.join(directory, 'electron.log'), 'a');
  let logOpen = true;
  const appendLog = (chunk) => {
    if (logOpen) fs.writeSync(electronLog, chunk);
  };
  const application = await _electron.launch({
    executablePath: electronExecutable,
    // Node's -r loads the probe into main before main.js (Playwright drops
    // NODE_OPTIONS). chromiumSandbox keeps Chromium's OS sandbox on Linux,
    // where Playwright would otherwise add --no-sandbox.
    args: ['-r', PROBE, appDir, `--user-data-dir=${userData}`],
    chromiumSandbox: true,
    cwd: directory,
    env: isolatedEnvironment(directory, extra),
    timeout: REVEAL_TIMEOUT_MS,
  });
  const child = application.process();
  child.stdout?.on('data', appendLog);
  child.stderr?.on('data', appendLog);
  let exited = false;
  const exit = new Promise((resolve) => {
    const settle = (code, signal) => {
      exited = true;
      resolve({ code, signal });
    };
    child.once('exit', settle);
    // The listener is attached after launch returns; an application that has
    // already exited will not emit again.
    if (child.exitCode !== null || child.signalCode !== null) {
      settle(child.exitCode, child.signalCode);
    }
  });

  const run = {
    name,
    directory,
    userData,
    application,
    probe: () => readProbe(probeLog),
    /** Resolve with the exit code and signal, or fail once the time is up. */
    async waitForExit(timeoutMs = 30_000) {
      let timer;
      const timedOut = new Promise((_, reject) => {
        timer = setTimeout(
          () => reject(new Error(`${name}: the application did not exit within ${timeoutMs} ms\n${formatProbe(readProbe(probeLog))}`)),
          timeoutMs
        );
      });
      try {
        return await Promise.race([exit, timedOut]);
      } finally {
        clearTimeout(timer);
      }
    },
    async waitForProbe(predicate, description, timeoutMs = REVEAL_TIMEOUT_MS) {
      const deadline = Date.now() + timeoutMs;
      for (;;) {
        const events = readProbe(probeLog);
        const found = events.find(predicate);
        if (found) return found;
        if (exited) {
          throw new Error(`${name}: the application exited before ${description}\n${formatProbe(events)}`);
        }
        if (Date.now() > deadline) {
          throw new Error(`${name}: timed out waiting for ${description}\n${formatProbe(events)}`);
        }
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
    },
    /** Resolve with the first window's page once the window has been revealed. */
    async revealedPage() {
      await run.waitForProbe((event) => event.event === 'shown-document' ||
        event.event === 'shown-document-unavailable', 'the window to be revealed');
      return application.firstWindow();
    },
    async close() {
      const evidence = process.env.PUMAS_GUI_ACCEPTANCE_EVIDENCE;
      if (evidence && !exited) {
        const page = application.windows()[0];
        await page?.screenshot({ path: path.join(directory, 'screen.png') }).catch(() => {});
      }
      if (!exited) {
        await Promise.race([
          application.close().catch(() => {}),
          new Promise((resolve) => setTimeout(resolve, 30_000).unref()),
        ]);
      }
      if (!exited) killTree(child);
      const result = await Promise.race([
        exit,
        new Promise((resolve) => setTimeout(() => resolve({ code: null, signal: 'exit-not-observed' }), 30_000).unref()),
      ]);
      logOpen = false;
      fs.closeSync(electronLog);
      if (evidence) {
        const target = path.join(evidence, inputs.variant, name);
        fs.mkdirSync(target, { recursive: true });
        for (const file of ['probe.jsonl', 'electron.log', 'screen.png']) {
          const source = path.join(directory, file);
          if (fs.existsSync(source)) fs.copyFileSync(source, path.join(target, file));
        }
      }
      return result;
    },
  };
  return run;
}

/**
 * On Windows, Playwright starts Electron through a shell, so the launched
 * process is that shell; end the whole tree, or Electron outlives the run.
 */
function killTree(child) {
  if (process.platform === 'win32' && child.pid !== undefined) {
    spawnSync('taskkill', ['/pid', String(child.pid), '/T', '/F'], { stdio: 'ignore' });
  } else {
    child.kill('SIGKILL');
  }
}

function readProbe(probeLog) {
  if (!fs.existsSync(probeLog)) return [];
  return fs.readFileSync(probeLog, 'utf8')
    .split('\n')
    .filter((line) => line.length > 0)
    .map((line) => JSON.parse(line));
}

export function formatProbe(events) {
  return events.map((event) => `  ${event.seq} ${event.event} ${JSON.stringify({ ...event, seq: undefined, t: undefined, event: undefined })}`).join('\n');
}

/** Sequence number of the first event with this name, or undefined. */
export function firstSeq(events, name, predicate = () => true) {
  return events.find((event) => event.event === name && predicate(event))?.seq;
}

/**
 * The reveal barrier, as observed in this run: main inserted its marker
 * stylesheet, removed it after a marker frame, and only then showed the
 * window; the window was hidden until then; and at the moment of reveal the
 * document already showed the expected terminal screen with no marker.
 *
 * expected.commit: the presentation the renderer must have committed before
 * the reveal, or null when no renderer commit is possible (no preload).
 * expected.heading: the first heading the user sees at reveal.
 */
export function assertRevealBarrier(events, expected) {
  const context = `\n${formatProbe(events)}`;
  const created = events.find((event) => event.event === 'window-created');
  assert.ok(created, `no window was created${context}`);
  assert.equal(created.visible, false, `the window was visible when created${context}`);
  const shows = events.filter((event) => event.event === 'show-called');
  assert.equal(shows.length, 1, `the window must be shown exactly once${context}`);
  const shown = shows[0].seq;
  const inserted = firstSeq(events, 'marker-inserted');
  const removed = firstSeq(events, 'marker-removed');
  assert.ok(inserted !== undefined && inserted < shown, `no marker before the reveal${context}`);
  assert.ok(removed !== undefined && inserted < removed && removed < shown,
    `the marker was not removed before the reveal${context}`);
  if (expected.commit === null) {
    assert.equal(firstSeq(events, 'renderer-committed'), undefined, `unexpected renderer commit${context}`);
  } else {
    const committed = events.filter((event) => event.event === 'renderer-committed' && event.seq < shown);
    assert.ok(committed.length > 0, `the renderer did not commit before the reveal${context}`);
    assert.equal(committed.at(-1).presentation, expected.commit, `wrong committed presentation${context}`);
  }
  const sample = events.find((event) => event.event === 'shown-document');
  assert.ok(sample, `the document at reveal could not be sampled${context}`);
  assert.equal(sample.markerPresent, false, `the marker was visible at reveal${context}`);
  assert.notEqual(sample.heading, 'Checking library', `a checking frame was revealed${context}`);
  if (expected.heading !== undefined) {
    assert.equal(sample.heading, expected.heading, `wrong screen at reveal${context}`);
  }
  assert.equal(firstSeq(events, 'native-fatal'), undefined, `a fatal startup dialog was raised${context}`);
  return sample;
}
