'use strict';
/**
 * Test instrumentation for the GUI acceptance runs. The harness loads it into
 * the Electron main process with Node's `-r`, before the built main.js runs.
 * It is never part of a build or package.
 *
 * It observes, without changing what the application decides:
 * - the window lifecycle and the reveal barrier (marker stylesheet inserted
 *   and removed, the renderer's committed presentation, the visibility
 *   timeout, preload failure, and the moment the window is shown, with the
 *   document state sampled at that moment);
 *
 * and it stands in at the operating-system boundary, so a test run never
 * opens a browser, a native dialog or a new process:
 * - shell.openExternal records the URL instead of opening the system browser;
 * - dialog.showOpenDialog returns the directory named by
 *   PUMAS_GUI_ACCEPTANCE_OPEN_DIALOG_PATH (or a cancellation);
 * - dialog.showErrorBox records the fatal message instead of blocking;
 * - app.relaunch records the request instead of starting a new process.
 *
 * Faults are injected only when named in PUMAS_GUI_ACCEPTANCE_FAULT
 * (comma-separated):
 * - `backend-never-ready` runs, in place of the backend, a process that never
 *   announces readiness but exits on stdin EOF as the backend does (a hung
 *   backend, on every platform);
 * - `root-state-hangs` leaves the renderer's startup-state request
 *   unanswered, so only the presentation watchdog can end startup.
 *
 * Every observation is one JSON line in PUMAS_GUI_ACCEPTANCE_PROBE_LOG, with a
 * sequence number that orders events within this process.
 */
const childProcess = require('node:child_process');
const fs = require('node:fs');
const Module = require('node:module');
const path = require('node:path');

const probeLog = process.env.PUMAS_GUI_ACCEPTANCE_PROBE_LOG;
if (!probeLog) {
  throw new Error('main-probe.cjs requires PUMAS_GUI_ACCEPTANCE_PROBE_LOG');
}

const MARKER_SELECTOR = 'html::after';
const PRESENTATION_COMMITTED_CHANNEL = 'launcher-root:presentation-committed';
const PRESENTATION_TIMEOUT_CHANNEL = 'launcher-root:presentation-timeout';
const ROOT_STATE_CHANNEL = 'launcher:getRootState';
const unansweredReplies = [];
const FAULTS = new Set((process.env.PUMAS_GUI_ACCEPTANCE_FAULT ?? '').split(',').filter(Boolean));

let sequence = 0;
function record(event, detail = {}) {
  sequence += 1;
  fs.appendFileSync(probeLog, `${JSON.stringify({ seq: sequence, t: Date.now(), event, ...detail })}\n`);
}

// What the user would see at the moment of reveal. Runs in the page's main
// world; it reads the document and changes nothing.
const SAMPLE_SHOWN_DOCUMENT = `(() => {
  const after = getComputedStyle(document.documentElement, '::after');
  const heading = document.querySelector('h1');
  return {
    heading: heading ? heading.textContent.trim() : null,
    text: document.body ? document.body.innerText.slice(0, 2000) : '',
    markerPresent: after.content !== 'none' && after.backgroundColor === 'rgb(211, 211, 211)',
  };
})()`;

// The probe installs itself on the first require('electron'), which comes
// before main.js registers anything (and works however early `-r` runs).
const originalLoad = Module._load;
let installed = false;
Module._load = function loadWithProbe(request, ...rest) {
  const loaded = originalLoad.call(this, request, ...rest);
  if (request === 'electron' && !installed) {
    installed = true;
    install(loaded);
  }
  return loaded;
};

function install({ app, dialog, ipcMain, shell }) {
  if (FAULTS.has('backend-never-ready')) {
    const spawn = childProcess.spawn;
    childProcess.spawn = (command, args, options) => {
      const backend = process.env.PUMAS_RPC_BINARY;
      if (!backend || path.resolve(String(command)) !== path.resolve(backend)) return spawn(command, args, options);
      record('fault-injected', { fault: 'backend-never-ready' });
      // This Electron binary as plain Node: alive and silent, never ready,
      // and like the backend it exits when its stdin closes.
      const neverReady = "process.stdin.on('end', () => process.exit(0)); process.stdin.resume();";
      return spawn(process.execPath, ['-e', neverReady], {
        ...options,
        env: { ...options?.env, ELECTRON_RUN_AS_NODE: '1' },
      });
    };
  }

  shell.openExternal = async (url, options) => {
    record('open-external', { url: String(url), hasOptions: options !== undefined });
  };

  dialog.showOpenDialog = async (...args) => {
    const options = args.length > 1 ? args[1] : args[0];
    const selected = process.env.PUMAS_GUI_ACCEPTANCE_OPEN_DIALOG_PATH;
    record('open-dialog', { title: options?.title ?? null, selected: selected ?? null });
    return selected
      ? { canceled: false, filePaths: [selected] }
      : { canceled: true, filePaths: [] };
  };

  dialog.showErrorBox = (title, content) => {
    record('native-fatal', { title: String(title), content: String(content) });
  };

  app.relaunch = (options) => {
    record('relaunch-requested', { hasOptions: options !== undefined });
  };

  const originalHandle = ipcMain.handle.bind(ipcMain);
  ipcMain.handle = (channel, handler) => {
    if (channel === ROOT_STATE_CHANNEL && FAULTS.has('root-state-hangs')) {
      return originalHandle(channel, () => {
        record('fault-injected', { fault: 'root-state-hangs' });
        // Electron rejects an invoke whose reply was garbage-collected, so the
        // pending reply stays referenced for the life of the process.
        return new Promise((resolve) => { unansweredReplies.push(resolve); });
      });
    }
    if (channel !== PRESENTATION_COMMITTED_CHANNEL) {
      return originalHandle(channel, handler);
    }
    return originalHandle(channel, async (event, presentation, ...rest) => {
      record('renderer-committed', { presentation });
      return handler(event, presentation, ...rest);
    });
  };

  app.on('web-contents-created', (_event, contents) => {
    const markers = new Set();
    const insertCSS = contents.insertCSS.bind(contents);
    contents.insertCSS = async (css, options) => {
      const key = await insertCSS(css, options);
      if (typeof css === 'string' && css.includes(MARKER_SELECTOR)) {
        markers.add(key);
        record('marker-inserted');
      }
      return key;
    };
    const removeInsertedCSS = contents.removeInsertedCSS.bind(contents);
    contents.removeInsertedCSS = async (key) => {
      await removeInsertedCSS(key);
      if (markers.delete(key)) {
        record('marker-removed');
      }
    };
    // Frames the presentation owner receives while it proves the reveal, and
    // its repaint requests (bounded, for diagnosing a stalled barrier).
    let framesRecorded = 0;
    const beginFrameSubscription = contents.beginFrameSubscription.bind(contents);
    contents.beginFrameSubscription = (...args) => {
      const callback = args.at(-1);
      record('frames-subscribed');
      return beginFrameSubscription(...args.slice(0, -1), (image, dirty) => {
        if (framesRecorded < 40) {
          framesRecorded += 1;
          const { width, height } = image.getSize();
          record('frame', { width, height });
        }
        return callback(image, dirty);
      });
    };
    const capturePage = contents.capturePage.bind(contents);
    contents.capturePage = async (...args) => {
      const image = await capturePage(...args);
      const { width, height } = image.getSize();
      record('page-captured', { width, height });
      return image;
    };
    const invalidate = contents.invalidate.bind(contents);
    contents.invalidate = () => {
      record('repaint-requested');
      return invalidate();
    };
    const send = contents.send.bind(contents);
    contents.send = (channel, ...args) => {
      if (channel === PRESENTATION_TIMEOUT_CHANNEL) {
        record('visibility-timeout-sent');
      }
      return send(channel, ...args);
    };
    contents.on('preload-error', (_preloadEvent, _preloadPath, error) => {
      record('preload-error', { message: String(error?.message ?? error).slice(0, 300) });
    });
    contents.on('did-finish-load', () => record('document-loaded'));
    contents.on('render-process-gone', (_goneEvent, details) => {
      record('renderer-gone', { reason: details.reason });
    });
  });

  app.on('browser-window-created', (_event, window) => {
    record('window-created', { visible: window.isVisible() });
    const show = window.show.bind(window);
    window.show = () => {
      record('show-called');
      show();
    };
    window.once('show', () => {
      record('window-shown');
      window.webContents.executeJavaScript(SAMPLE_SHOWN_DOCUMENT, false).then(
        (state) => record('shown-document', state),
        (error) => record('shown-document-unavailable', { message: String(error?.message ?? error) })
      );
    });
  });

  app.on('will-quit', () => record('will-quit'));
  process.on('exit', (code) => record('process-exit', { code }));
}
