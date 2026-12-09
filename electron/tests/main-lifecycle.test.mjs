import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { runInNewContext } from 'node:vm';
import test from 'node:test';
import { setImmediate } from 'node:timers/promises';

const mainUrl = new URL('../dist/main.js', import.meta.url);
const requireMain = createRequire(mainUrl);
const { LibraryUpgradeCoordinator } = requireMain('./library-upgrade.js');
const { BackendStartupError } = requireMain('./backend-startup.js');

function createMainHarness({ root, bridgeRuntime, upgradeRuntime, packaged = false, argv = [], modules = {} } = {}) {
  const app = new EventEmitter();
  const ipcMain = new EventEmitter();
  const handlers = new Map();
  ipcMain.handle = (channel, handler) => { handlers.set(channel, handler); };
  const schemes = { privileged: [], handlers: new Map() };
  const protocol = {
    registerSchemesAsPrivileged(entries) { schemes.privileged.push(...entries); },
    handle(scheme, handler) { schemes.handlers.set(scheme, handler); },
  };
  const timers = new Set();
  const windows = [];
  const exits = [];
  const errors = [];
  let ready;
  const readiness = new Promise((resolve) => { ready = resolve; });
  Object.assign(app, {
    isPackaged: packaged,
    commandLine: { appendSwitch() {} },
    requestSingleInstanceLock: () => true,
    whenReady: () => readiness,
    getPath: () => root,
    quit() { app.emit('before-quit', { preventDefault() {} }); },
    exit(code) {
      exits.push(code);
      for (const window of windows) if (!window.destroyed) window.destroy();
    },
  });
  const distDir = root ? join(root, 'electron', 'dist') : fileURLToPath(new URL('../dist', import.meta.url));
  const resourcesPath = root ? join(root, 'resources') : '/opt/pumas/resources';
  const appEntryUrl = pathToFileURL(packaged
    ? join(resourcesPath, 'frontend', 'index.html')
    : join(distDir, '..', '..', 'frontend', 'dist', 'index.html')).href;
  const createContents = () => {
    const contents = new EventEmitter();
    const session = {
      permissionRequestHandler: null,
      permissionCheckHandler: null,
      devicePermissionHandler: null,
      setPermissionRequestHandler(handler) { this.permissionRequestHandler = handler; },
      setPermissionCheckHandler(handler) { this.permissionCheckHandler = handler; },
      setDevicePermissionHandler(handler) { this.devicePermissionHandler = handler; },
    };
    Object.assign(contents, {
      session,
      windowOpenHandler: null,
      mainFrame: { url: appEntryUrl },
      setWindowOpenHandler(handler) { contents.windowOpenHandler = handler; },
      sent: [],
      send(channel, payload) { contents.sent.push([channel, payload]); },
      devToolsOpened: 0,
      openDevTools() { contents.devToolsOpened += 1; },
    });
    return contents;
  };
  class BrowserWindow extends EventEmitter {
    destroyed = false;
    contents = createContents();
    loads = [];
    constructor(options) {
      super();
      this.options = options;
      this.contents.isDestroyed = () => this.destroyed;
      windows.push(this);
    }
    static getAllWindows() { return windows.filter((window) => !window.destroyed); }
    get webContents() {
      if (this.destroyed) throw new TypeError('Object has been destroyed');
      return this.contents;
    }
    isDestroyed() { return this.destroyed; }
    async loadFile(file) { this.loads.push({ file }); }
    async loadURL(url) { this.loads.push({ url }); }
    destroy() {
      this.destroyed = true;
      this.emit('closed');
      this.contents.emit('destroyed');
    }
  }
  const externalOpens = [];
  const shell = { async openExternal(url) { externalOpens.push(url); } };
  const logger = {
    transports: { file: {}, console: {} },
    debug() {}, info() {}, warn() {}, error(...args) { errors.push(args); },
  };
  const menus = [];
  const Menu = {
    buildFromTemplate: (template) => ({ template }),
    setApplicationMenu: (menu) => { menus.push(menu); },
  };
  const runtimeProcess = {
    argv,
    resourcesPath,
    env: root ? { PUMAS_RPC_BINARY: process.execPath } : {},
    platform: 'linux',
    on() {},
  };
  runInNewContext(readFileSync(mainUrl, 'utf8'), {
    exports: {},
    __dirname: distDir,
    process: runtimeProcess,
    setTimeout(callback) { timers.add(callback); return callback; },
    clearTimeout(callback) { timers.delete(callback); },
    require(specifier) {
      if (specifier === 'electron') return {
        app, BrowserWindow, ipcMain, shell, Menu, protocol,
      };
      if (specifier === 'electron-log') return logger;
      if (Object.hasOwn(modules, specifier)) return modules[specifier];
      if (specifier === './python-bridge' && bridgeRuntime) return bridgeRuntime.module;
      if (specifier === './library-upgrade' && upgradeRuntime) return upgradeRuntime;
      if (specifier === './launcher-root' && root) {
        const exports = {};
        runInNewContext(readFileSync(new URL('../dist/launcher-root.js', import.meta.url), 'utf8'), {
          exports, require: requireMain, process: runtimeProcess,
        });
        return exports;
      }
      return requireMain(specifier);
    },
  });
  const appSender = () => {
    const contents = windows[0].webContents;
    return { sender: contents, senderFrame: contents.mainFrame };
  };
  return {
    app, ipcMain, handlers, timers, windows, ready, exits, errors,
    appEntryUrl, createContents, externalOpens, appSender, menus, schemes,
  };
}

test('closing the native window settles presentation without accessing its destroyed getter', async () => {
  const { app, timers, windows } = createMainHarness();
  const activation = app.listeners('activate')[0]();
  // Let the native load finish so the closed lifecycle is installed.
  await setImmediate();
  const [window] = windows;
  try {
    assert.doesNotThrow(() => window.destroy());
    await activation;
    assert.equal(timers.size, 0, 'closed presentation must release its deadline');
    // A later activation must be able to own a new window.
    const replacement = app.listeners('activate')[0]();
    await setImmediate();
    assert.equal(windows.length, 2);
    windows[1].destroy();
    await replacement;
  } finally {
    timers.clear();
  }
});

function createFailedProcessRuntime() {
  const timers = new Set();
  const requests = [];
  const children = [];
  let now = 0;
  const module = {};
  runInNewContext(readFileSync(new URL('../dist/python-bridge.js', import.meta.url), 'utf8'), {
    exports: module,
    Buffer,
    process: { env: {} },
    Date: { now: () => now },
    setTimeout(callback, delayMs) {
      const timer = { callback, delayMs };
      timers.add(timer);
      return timer;
    },
    clearTimeout(timer) { timers.delete(timer); },
    require(specifier) {
      if (specifier === 'electron-log') return { debug() {}, info() {}, warn() {}, error() {} };
      if (specifier === 'child_process') return {
        spawn(_cmd, _args, options) {
          const child = new EventEmitter();
          child.stdout = new EventEmitter();
          child.stderr = new EventEmitter();
          // The backend announces its bound port and this launch's nonce.
          const nonce = options.env.PUMAS_RPC_LAUNCH_NONCE;
          queueMicrotask(() => child.stdout.emit('data', Buffer.from(
            `PUMAS_RPC_READY=${JSON.stringify({ version: 1, port: 49152, nonce })}\n`)));
          children.push(child);
          return child;
        },
      };
      if (specifier === 'http') return {
        request() {
          const request = new EventEmitter();
          Object.assign(request, { write() {}, end() {}, destroy() {} });
          requests.push(request);
          return request;
        },
      };
      return requireMain(specifier);
    },
  });
  return { module, timers, requests, children, expireStartup() { now = 30_000; } };
}

test('failed backend startup preserves the recovery window and never publishes ready', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pumas-main-lifecycle-'));
  mkdirSync(join(root, 'shared-resources', 'models'), { recursive: true });
  const runtime = createFailedProcessRuntime();
  const harness = createMainHarness({ root, bridgeRuntime: runtime });
  try {
    harness.ready();
    await setImmediate();
    assert.equal(runtime.children.length, 1);
    assert.equal(runtime.requests.length, 1);
    // Exercise the actual compiled main handler, not a copy of its sender guard.
    const contents = harness.windows[0].webContents;
    const bootstrap = { sender: contents, senderFrame: contents.mainFrame };
    harness.ipcMain.emit('launcher:getRootBootstrap', bootstrap);
    assert.equal(bootstrap.returnValue.status, 'initializing');
    for (const denied of [
      { sender: contents, senderFrame: {} },
      { sender: {}, senderFrame: contents.mainFrame },
    ]) {
      harness.ipcMain.emit('launcher:getRootBootstrap', denied);
      assert.equal(denied.returnValue, null);
    }
    assert.equal(runtime.requests.length, 1, 'bootstrap must not start another backend request');
    runtime.children[0].emit('exit', 1, null);
    runtime.children[0].emit('close', 1, null);
    await setImmediate();
    assert.deepEqual(
      [...runtime.timers].map((timer) => timer.delayMs).sort((a, b) => a - b),
      [],
      'startup refusal cancels its health request and must not schedule a restart'
    );
    runtime.expireStartup();
    runtime.requests[0].emit('error', new Error('connection refused'));
    await setImmediate();
    assert.equal(harness.exits.length, 0, 'failed startup must keep the recovery window open');
    const state = harness.handlers.get('launcher:getRootState')(harness.appSender());
    assert.equal(state.status, 'recovery-required');
    assert.equal(state.reason, 'backend-unavailable');
    assert.equal(state.action, 'select-library');
    harness.app.quit();
    await setImmediate();
    assert.equal(harness.exits.length, 1, 'the user can still close the recovery window');
    assert.equal(runtime.timers.size, 0, 'user close must settle startup requests and timers');
    assert.ok(harness.errors.some((args) => args.some((value) =>
      value?.cause?.message === 'Library backend could not start'
    )), 'cleanup must preserve the original startup failure');
  } finally {
    runtime.timers.clear();
    harness.timers.clear();
    rmSync(root, { recursive: true, force: true });
  }
});

test('a migration refusal drained after exit reaches recovery instead of crashing on every launch', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pumas-main-migration-'));
  mkdirSync(join(root, 'shared-resources', 'models'), { recursive: true });
  try {
    for (let launch = 0; launch < 2; launch += 1) {
      const runtime = createFailedProcessRuntime();
      const harness = createMainHarness({ root, bridgeRuntime: runtime });
      harness.ready();
      await setImmediate();
      const child = runtime.children[0];
      child.emit('exit', 1, null);
      // Node's exit event does not imply stdout is drained.
      child.stdout.emit('data', Buffer.from('PUMAS_STARTUP_FAILURE={"version":1,'));
      child.stdout.emit('data', Buffer.from('"reason":"migration-required"}\n'));
      child.emit('close', 1, null);
      await setImmediate();
      assert.equal(harness.exits.length, 0);
      const state = harness.handlers.get('launcher:getRootState')(harness.appSender());
      assert.equal(state.status, 'recovery-required');
      assert.equal(state.reason, 'migration-required');
      assert.equal(state.action, 'select-library');
      assert.equal(runtime.children.length, 1);
      assert.equal(runtime.timers.size, 0);
      harness.app.quit();
      await setImmediate();
      assert.equal(harness.exits.length, 1);
      harness.timers.clear();
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

for (const closeDuringUpgrade of [false, true]) {
  test(`main owns confirmed metadata upgrade through ${closeDuringUpgrade ? 'application close' : 'backend readiness'}`, async () => {
    const root = mkdtempSync(join(tmpdir(), 'pumas-main-upgrade-'));
    mkdirSync(join(root, 'shared-resources', 'models'), { recursive: true });
    let completeUpgrade;
    const pending = new Promise(resolve => { completeUpgrade = resolve; });
    const targets = [];
    let starts = 0;
    let stops = 0;
    let running = false;
    class FixtureBridge {
      isRunning() { return running; }
      async start() {
        if (++starts === 1) throw new BackendStartupError('migration-required');
        running = true;
      }
      async stop() {
        stops++; running = false;
        if (stops === 1) throw new Error('Retained nonzero startup exit');
      }
      startModelLibraryUpdateStream() {}
      startModelDownloadUpdateStream() {}
      startRuntimeProfileUpdateStream() {}
      startServingStatusUpdateStream() {}
      startStatusTelemetryUpdateStream() {}
      stopModelLibraryUpdateStream() {}
      stopModelDownloadUpdateStream() {}
      stopRuntimeProfileUpdateStream() {}
      stopServingStatusUpdateStream() {}
      stopStatusTelemetryUpdateStream() {}
    }
    const harness = createMainHarness({ root,
      bridgeRuntime: { module: { PythonBridge: FixtureBridge } },
      upgradeRuntime: { LibraryUpgradeCoordinator,
        runLibraryMetadataUpgrade: target => { targets.push(target); return pending; } },
    });
    try {
      harness.ready(); await setImmediate();
      assert.equal(harness.handlers.get('launcher:getRootState')(harness.appSender()).reason, 'migration-required');
      const contents = harness.windows[0].webContents;
      const invoke = harness.handlers.get('launcher:upgradeLibrary');
      const confirmation = { oldWritersStopped: true, noDowngradeAccepted: true };
      const sender = { sender: contents, senderFrame: contents.mainFrame };
      for (const denied of [{ ...sender, sender: {} }, { ...sender, senderFrame: {} }]) {
        assert.equal((await invoke(denied, confirmation)).status, 'unavailable');
      }
      assert.throws(() => invoke(sender, { ...confirmation, launcherRoot: '/renderer-selected' }), /both confirmations/);
      assert.equal(targets.length, 0);
      const attempt = invoke(sender, confirmation);
      assert.equal(invoke(sender, confirmation), attempt);
      assert.deepEqual(JSON.parse(JSON.stringify(targets)), [{ launcherRoot: root, rustBinaryPath: process.execPath }]);
      assert.equal((await harness.handlers.get('launcher:chooseLibraryRoot')(sender)).reason, 'chooser-unavailable');
      assert.equal(starts, 1, 'backend must not open before metadata work settles');
      if (closeDuringUpgrade) {
        harness.app.quit(); await setImmediate();
        assert.equal(harness.exits.length, 0);
        assert.equal(stops, 1, 'cleanup retains the upgrade operation after initial failed startup');
      }
      completeUpgrade();
      const result = await attempt;
      assert.equal(result.status, closeDuringUpgrade ? 'upgraded' : 'ready');
      if (!closeDuringUpgrade) {
        assert.equal(harness.handlers.get('launcher:getRootState')(sender).status, 'ready');
        assert.equal(starts, 2);
        assert.equal((await invoke(sender, confirmation)).status, 'ready');
        assert.equal(targets.length, 1);
        harness.app.quit();
      } else assert.equal(starts, 1, 'closing after conversion must not open another backend');
      await setImmediate();
      assert.equal(stops, 2);
      assert.equal(harness.exits.length, 1);
    } finally {
      completeUpgrade();
      for (const window of harness.windows) if (!window.destroyed) window.destroy();
      harness.timers.clear();
      rmSync(root, { recursive: true, force: true });
    }
  });
}

test('actual main liveness IPC validates requests and scalar results without retries', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pumas-main-liveness-'));
  mkdirSync(join(root, 'shared-resources', 'models'), { recursive: true });
  const calls = [];
  let response = false;
  class FixtureBridge {
    isRunning() { return true; }
    async start() {}
    async stop() {}
    startModelLibraryUpdateStream() {}
    startModelDownloadUpdateStream() {}
    startRuntimeProfileUpdateStream() {}
    startServingStatusUpdateStream() {}
    startStatusTelemetryUpdateStream() {}
    stopModelLibraryUpdateStream() {}
    stopModelDownloadUpdateStream() {}
    stopRuntimeProfileUpdateStream() {}
    stopServingStatusUpdateStream() {}
    stopStatusTelemetryUpdateStream() {}
    async call(method, params) {
      calls.push({ method, params });
      if (response instanceof Error) throw response;
      return response;
    }
  }
  const harness = createMainHarness({ root, bridgeRuntime: { module: { PythonBridge: FixtureBridge } } });
  try {
    harness.ready();
    await setImmediate();
    const invokeApi = harness.handlers.get('api:call');
    assert.equal(typeof invokeApi, 'function');
    const invoke = (_event, method, params) => invokeApi(harness.appSender(), method, params);
    for (const method of ['is_ollama_running', 'is_torch_running']) {
      for (const params of [undefined, {}]) {
        for (const value of [true, false]) {
          response = value;
          assert.equal(await invoke({}, method, params), value);
          assert.deepEqual(JSON.parse(JSON.stringify(calls.at(-1))), { method, params: {} });
        }
      }
      const beforeInvalid = calls.length;
      for (const params of [null, [], true, 1, '', { app_id: 'ollama' }, { extra: true }]) {
        await assert.rejects(invoke({}, method, params), /Invalid API params/);
      }
      assert.equal(calls.length, beforeInvalid, 'invalid requests never reach the backend');
      for (const invalid of [undefined, null, 0, 1, '', 'false', [], {}, { success: true }, { running: false }]) {
        response = invalid;
        const before = calls.length;
        await assert.rejects(invoke({}, method, {}), /Desktop contract invalid/);
        assert.equal(calls.length, before + 1, 'malformed reads do not retry');
      }
      response = new Error('liveness transport unavailable');
      const before = calls.length;
      await assert.rejects(invoke({}, method, {}), /liveness transport unavailable/);
      assert.equal(calls.length, before + 1);
    }
    for (const value of [{ status: 'idle', secret: 'synthetic-main-secret' }, new Error('synthetic-main-secret')]) {
      response = value;
      await assert.rejects(invoke({}, 'get_s3_model_import', {}), error =>
        !String(error).includes('synthetic-main-secret') && error.message.includes('Observe the same operation'));
    }
    response = { status: 'rejected', error: { code: -32003, class: 'conflict', message: 'synthetic-main-secret' } };
    const source = await invoke({}, 'get_s3_model_import', {});
    assert.equal(source.error.class, 'conflict');
    assert.ok(!JSON.stringify(source).includes('synthetic-main-secret'));
    // Other routes retain their existing response contract.
    response = { success: true, running: false };
    assert.equal(await invoke({}, 'get_app_status', { app_id: 'ollama' }), response);
    assert.deepEqual(harness.errors, []);
  } finally {
    for (const window of harness.windows) window.destroy();
    harness.timers.clear();
    rmSync(root, { recursive: true, force: true });
  }
});

test('main installs window, navigation and permission guards that deny remote documents', async () => {
  const harness = createMainHarness();
  const activation = harness.app.listeners('activate')[0]();
  await setImmediate();
  const [window] = harness.windows;
  const contents = window.webContents;
  try {
    assert.equal(typeof contents.windowOpenHandler, 'function', 'window-open handler must be installed');
    for (const event of ['will-navigate', 'will-redirect', 'will-attach-webview']) {
      assert.ok(contents.listenerCount(event) > 0, `${event} guard must be installed`);
    }

    // Child windows never open; validated http(s) URLs go to the system browser.
    assert.deepEqual(contents.windowOpenHandler({ url: 'https://example.test/model' }), { action: 'deny' });
    for (const url of ['javascript:alert(1)', 'file:///etc/passwd', 'data:text/html,x', harness.appEntryUrl]) {
      assert.deepEqual(contents.windowOpenHandler({ url }), { action: 'deny' });
    }
    await setImmediate();
    assert.deepEqual(harness.externalOpens, ['https://example.test/model']);

    for (const event of ['will-navigate', 'will-redirect']) {
      for (const url of ['https://example.test/', 'http://127.0.0.1:3000/', 'file:///etc/passwd']) {
        let prevented = false;
        contents.emit(event, { preventDefault() { prevented = true; } }, url);
        assert.equal(prevented, true, `${event} to ${url} must be denied`);
      }
      let prevented = false;
      contents.emit(event, { preventDefault() { prevented = true; } }, `${harness.appEntryUrl}#models`);
      assert.equal(prevented, false, `${event} within the application stays allowed`);
    }
    let webviewPrevented = false;
    contents.emit('will-attach-webview', { preventDefault() { webviewPrevented = true; } });
    assert.equal(webviewPrevented, true);

    const { session } = contents;
    const request = (permission, requestingUrl, isMainFrame = true) => {
      let granted;
      session.permissionRequestHandler(contents, permission, (value) => { granted = value; }, { requestingUrl, isMainFrame });
      return granted;
    };
    for (const permission of ['media', 'geolocation', 'notifications', 'openExternal', 'fullscreen', 'clipboard-read']) {
      assert.equal(request(permission, harness.appEntryUrl), false, `${permission} must be denied`);
      assert.equal(session.permissionCheckHandler(contents, permission, 'file://', { requestingUrl: harness.appEntryUrl, isMainFrame: true }), false);
    }
    assert.equal(request('clipboard-sanitized-write', harness.appEntryUrl), true, 'copy buttons keep clipboard writes');
    assert.equal(request('clipboard-sanitized-write', 'https://example.test/'), false);
    assert.equal(request('clipboard-sanitized-write', harness.appEntryUrl, false), false);
    assert.equal(session.devicePermissionHandler(), false);

    // Any later renderer gets the same guards.
    const later = harness.createContents();
    harness.app.emit('web-contents-created', {}, later);
    assert.deepEqual(later.windowOpenHandler({ url: 'https://example.test/other' }), { action: 'deny' });
    assert.ok(later.listenerCount('will-navigate') > 0);
  } finally {
    window.destroy();
    await activation;
    harness.timers.clear();
  }
});

test('main IPC refuses senders other than the application document in the main frame', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pumas-main-sender-'));
  mkdirSync(join(root, 'shared-resources', 'models'), { recursive: true });
  const calls = [];
  class FixtureBridge {
    isRunning() { return true; }
    async start() {}
    async stop() {}
    startModelLibraryUpdateStream() {}
    startModelDownloadUpdateStream() {}
    startRuntimeProfileUpdateStream() {}
    startServingStatusUpdateStream() {}
    startStatusTelemetryUpdateStream() {}
    stopModelLibraryUpdateStream() {}
    stopModelDownloadUpdateStream() {}
    stopRuntimeProfileUpdateStream() {}
    stopServingStatusUpdateStream() {}
    stopStatusTelemetryUpdateStream() {}
    async call(method) { calls.push(method); return { success: true }; }
  }
  const harness = createMainHarness({ root, bridgeRuntime: { module: { PythonBridge: FixtureBridge } } });
  try {
    harness.ready();
    await setImmediate();
    const contents = harness.windows[0].webContents;
    const refused = [
      {},
      { sender: harness.createContents(), senderFrame: contents.mainFrame },
      { sender: contents, senderFrame: { url: harness.appEntryUrl } },
      { sender: contents, senderFrame: null },
    ];
    for (const [channel, handler] of harness.handlers) {
      // These two report refusal in their own result contracts (covered above).
      if (channel === 'launcher:upgradeLibrary' || channel === 'launcher-root:presentation-committed') continue;
      for (const event of refused) {
        await assert.rejects(async () => handler(event, 'get_app_status', { app_id: 'ollama' }),
          /sender is not the application window/, `${channel} must refuse a foreign sender`);
      }
    }
    // The main frame itself, once it shows a remote document, is refused too.
    contents.mainFrame.url = 'https://example.test/';
    await assert.rejects(async () => harness.handlers.get('api:call')(harness.appSender(), 'get_app_status', { app_id: 'ollama' }),
      /sender is not the application window/);
    contents.mainFrame.url = harness.appEntryUrl;
    assert.deepEqual(calls, [], 'refused IPC never reaches the backend');
    assert.deepEqual(await harness.handlers.get('api:call')(harness.appSender(), 'get_app_status', { app_id: 'ollama' }), { success: true });
    assert.deepEqual(calls, ['get_app_status']);
  } finally {
    for (const window of harness.windows) if (!window.destroyed) window.destroy();
    harness.timers.clear();
    rmSync(root, { recursive: true, force: true });
  }
});

test('packaged builds ignore --dev and --debug and install a menu without DevTools', async () => {
  for (const packaged of [true, false]) {
    const harness = createMainHarness({ packaged, argv: ['electron', '.', '--dev', '--debug'] });
    const activation = harness.app.listeners('activate')[0]();
    await setImmediate();
    const [window] = harness.windows;
    try {
      if (packaged) {
        assert.deepEqual(window.loads, [{ file: join('/opt/pumas/resources', 'frontend', 'index.html') }],
          'a packaged build never loads the dev server');
        assert.equal(window.options.webPreferences.devTools, false);
        assert.equal(window.webContents.devToolsOpened, 0);
        let prevented = false;
        window.webContents.emit('will-navigate', { preventDefault() { prevented = true; } }, 'http://127.0.0.1:3000/');
        assert.equal(prevented, true, 'the dev-server origin is not an application document when packaged');
      } else {
        assert.deepEqual(window.loads, [{ url: 'http://127.0.0.1:3000' }]);
        assert.equal(window.options.webPreferences.devTools, true);
        assert.equal(window.webContents.devToolsOpened, 1);
      }
    } finally {
      window.destroy();
      await activation;
      harness.timers.clear();
    }
    // The menu is installed at app ready; activation alone does not set it.
    assert.deepEqual(harness.menus, []);
  }
});

test('the packaged application menu has no DevTools or reload entries', async () => {
  const harness = createMainHarness({ packaged: true, argv: ['--debug'] });
  harness.ready();
  await setImmediate();
  try {
    assert.equal(harness.menus.length, 1);
    const roles = harness.menus[0].template.map((item) => item.role);
    assert.ok(roles.includes('editMenu'), 'copy/paste accelerators stay available');
    for (const role of ['viewMenu', 'toggleDevTools', 'reload', 'forceReload']) {
      assert.ok(!roles.includes(role), `${role} must not be in the packaged menu`);
    }
  } finally {
    for (const window of harness.windows) if (!window.destroyed) window.destroy();
    harness.timers.clear();
  }
});

const UPDATE_STREAM_METHODS = {
  'model-library': 'ModelLibrary',
  'model-download': 'ModelDownload',
  'runtime-profile': 'RuntimeProfile',
  'serving-status': 'ServingStatus',
  'status-telemetry': 'StatusTelemetry',
};
const UPDATE_STREAM_NAMES = Object.keys(UPDATE_STREAM_METHODS);

/** A page identity as preload generates one per document; `n` picks the document. */
const pageIdentity = (n) => n.toString(16).padStart(32, '0');
const FIRST_PAGE = pageIdentity(1);

/**
 * The real compiled main with a backend fixture that records which update
 * streams it serves, observed through the real subscription owner main builds.
 */
async function startStreamDesktop() {
  const root = mkdtempSync(join(tmpdir(), 'pumas-main-streams-'));
  mkdirSync(join(root, 'shared-resources', 'models'), { recursive: true });
  const backend = { bridge: null, forwarders: new Map(), starts: new Map() };
  class FixtureBridge {
    constructor(options) {
      this.options = options;
      this.alive = false;
      backend.bridge = this;
    }
    isRunning() { return this.alive; }
    async start() {
      this.alive = true;
      this.options.onReady?.();
    }
    async stop() {
      if (!this.alive) return;
      this.alive = false;
      this.options.onExit?.('the backend exited (code=0, signal=null)');
    }
    async call() { return {}; }
    getPort() { return null; }
  }
  for (const [stream, method] of Object.entries(UPDATE_STREAM_METHODS)) {
    FixtureBridge.prototype[`start${method}UpdateStream`] = function (onUpdate, onLoss) {
      if (!this.alive) throw new Error('Backend bridge not running');
      backend.forwarders.set(stream, { onUpdate, onLoss });
      backend.starts.set(stream, (backend.starts.get(stream) ?? 0) + 1);
    };
    FixtureBridge.prototype[`stop${method}UpdateStream`] = function () {
      backend.forwarders.delete(stream);
    };
  }
  const subscriptions = requireMain('./stream-subscriptions.js');
  let owner = null;
  class ObservedOwner extends subscriptions.StreamSubscriptionOwner {
    constructor(...args) {
      super(...args);
      owner = this;
    }
  }
  const harness = createMainHarness({
    root,
    bridgeRuntime: { module: { PythonBridge: FixtureBridge } },
    modules: { './stream-subscriptions': { ...subscriptions, StreamSubscriptionOwner: ObservedOwner } },
  });
  harness.ready();
  await setImmediate();
  assert.ok(owner, 'main owns one stream subscription owner');
  assert.equal(backend.bridge?.isRunning(), true);
  const senderOf = (window) => ({ sender: window.webContents, senderFrame: window.webContents.mainFrame });
  const invoke = (channel, window = harness.windows[0], page = FIRST_PAGE) =>
    harness.handlers.get(channel)(senderOf(window), page);
  return {
    harness,
    backend,
    owner,
    subscribe: (stream, window, page) => invoke(`${stream}:subscribe`, window, page),
    unsubscribe: (stream, window, page) => invoke(`${stream}:unsubscribe`, window, page),
    /** A full-page navigation (reload) commits in the window: Electron's `did-navigate`. */
    reload: (window = harness.windows[0]) =>
      window.webContents.emit('did-navigate', {}, 'file:///app/index.html', 200, 'OK'),
    running: (stream) => backend.forwarders.has(stream),
    counted: (stream) => ({ ...owner.state(stream) }),
    dispose() {
      for (const window of harness.windows) if (!window.destroyed) window.destroy();
      harness.timers.clear();
      rmSync(root, { recursive: true, force: true });
    },
  };
}

const counted = (subscriptions, windows, transport, transportLosses = 0) =>
  ({ subscriptions, windows, transport, transportLosses });

test('desktop stream subscriptions: subscribe starts each backend stream once, counted for its window', async () => {
  const desktop = await startStreamDesktop();
  try {
    for (const stream of UPDATE_STREAM_NAMES) {
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'));
      assert.equal(desktop.running(stream), false, `${stream} must not run before a window subscribes`);
    }
    for (const stream of UPDATE_STREAM_NAMES) {
      desktop.subscribe(stream);
      desktop.subscribe(stream);
    }
    const contents = desktop.harness.windows[0].webContents;
    for (const stream of UPDATE_STREAM_NAMES) {
      assert.deepEqual(desktop.counted(stream), counted(2, 1, 'running'));
      assert.equal(desktop.owner.windowSubscriptions(stream, contents), 2);
      assert.equal(desktop.running(stream), true);
      assert.equal(desktop.backend.starts.get(stream), 1, `${stream} starts once for many subscriptions`);
      desktop.backend.forwarders.get(stream).onUpdate({ cursor: `${stream}:1` });
      assert.deepEqual(contents.sent.at(-1), [`${stream}:update`, { cursor: `${stream}:1` }]);
    }
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: unsubscribe releases one count, stops after the last, and refuses with a reason', async () => {
  const desktop = await startStreamDesktop();
  try {
    for (const stream of UPDATE_STREAM_NAMES) {
      desktop.subscribe(stream);
      desktop.subscribe(stream);
      desktop.unsubscribe(stream);
      assert.deepEqual(desktop.counted(stream), counted(1, 1, 'running'));
      assert.equal(desktop.running(stream), true);
      desktop.unsubscribe(stream);
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'));
      assert.equal(desktop.running(stream), false, `${stream} stops with its last subscription`);
      assert.throws(() => desktop.unsubscribe(stream),
        new RegExp(`^StreamSubscriptionRefusedError: This window holds no ${stream} subscription to release\\.$`));
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'), 'a refused release changes nothing');
    }
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: closing the window releases its subscriptions and stops their streams', async () => {
  const desktop = await startStreamDesktop();
  try {
    for (const stream of UPDATE_STREAM_NAMES) desktop.subscribe(stream);
    desktop.subscribe('model-download');
    const [window] = desktop.harness.windows;
    window.destroy();
    for (const stream of UPDATE_STREAM_NAMES) {
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'));
      assert.equal(desktop.running(stream), false, `closing the window stops ${stream}`);
    }
    assert.equal(desktop.backend.bridge.isRunning(), true, 'the backend outlives the window');
    assert.equal(window.contents.listenerCount('destroyed'), 0, 'no listener is left on the closed window');
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: a reopened window starts from zero and can subscribe again', async () => {
  const desktop = await startStreamDesktop();
  try {
    for (const stream of UPDATE_STREAM_NAMES) desktop.subscribe(stream);
    const [closed] = desktop.harness.windows;
    closed.destroy();
    const activation = desktop.harness.app.listeners('activate')[0]();
    await setImmediate();
    const reopened = desktop.harness.windows[1];
    for (const stream of UPDATE_STREAM_NAMES) {
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'), 'the new window inherits nothing');
      desktop.subscribe(stream, reopened);
      assert.deepEqual(desktop.counted(stream), counted(1, 1, 'running'));
      assert.equal(desktop.owner.windowSubscriptions(stream, reopened.webContents), 1);
      assert.equal(desktop.backend.starts.get(stream), 2, `${stream} restarts for the new window`);
      const closedSent = closed.contents.sent.length;
      desktop.backend.forwarders.get(stream).onUpdate({ cursor: `${stream}:2` });
      assert.deepEqual(reopened.contents.sent.at(-1), [`${stream}:update`, { cursor: `${stream}:2` }]);
      assert.equal(closed.contents.sent.length, closedSent, 'the closed window receives nothing');
    }
    reopened.destroy();
    await activation;
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: transport loss reaches subscribers and ends in a counted state', async () => {
  const desktop = await startStreamDesktop();
  try {
    const contents = desktop.harness.windows[0].webContents;
    for (const stream of UPDATE_STREAM_NAMES) desktop.subscribe(stream);
    desktop.unsubscribe('runtime-profile');
    const subscribed = UPDATE_STREAM_NAMES.filter((stream) => stream !== 'runtime-profile');
    const firstForwarders = new Map(desktop.backend.forwarders);

    // The stream ended while the backend runs: told, counted, and the
    // forwarder is kept for the bridge to reconnect.
    for (const stream of subscribed) {
      firstForwarders.get(stream).onLoss(`${stream} stream ended`);
      assert.deepEqual(contents.sent.at(-1), [`${stream}:error`, { message: `${stream} stream ended` }]);
      assert.deepEqual(desktop.counted(stream), counted(1, 1, 'running', 1));
      assert.equal(desktop.running(stream), true);
    }

    // The backend exited: every forwarder stops, subscribers are told, counts are held.
    const bridge = desktop.backend.bridge;
    bridge.alive = false;
    bridge.options.onExit('the backend exited (code=1, signal=null)');
    for (const stream of subscribed) {
      assert.equal(desktop.running(stream), false);
      assert.deepEqual(desktop.counted(stream), counted(1, 1, 'waiting-for-backend', 2));
      assert.ok(contents.sent.some(([channel, payload]) => channel === `${stream}:error` &&
        payload.message === `${stream} updates stopped: the backend exited (code=1, signal=null)`));
    }
    assert.deepEqual(desktop.counted('runtime-profile'), counted(0, 0, 'idle'));
    assert.ok(!contents.sent.some(([channel]) => channel === 'runtime-profile:error'),
      'a stream without subscribers reports nothing');

    // A subscription made while the backend is away is counted and waits.
    desktop.subscribe('model-download');
    assert.deepEqual(desktop.counted('model-download'), counted(2, 1, 'waiting-for-backend', 2));
    assert.equal(desktop.running('model-download'), false);

    // The restarted backend serves every stream that still has subscribers, once.
    bridge.alive = true;
    bridge.options.onReady();
    for (const stream of subscribed) {
      assert.equal(desktop.running(stream), true);
      assert.equal(desktop.backend.starts.get(stream), 2);
      assert.equal(desktop.counted(stream).transport, 'running');
    }
    assert.deepEqual(desktop.counted('model-download'), counted(2, 1, 'running', 2));
    assert.equal(desktop.running('runtime-profile'), false, 'an unsubscribed stream stays stopped');

    // The replaced forwarder can no longer report into the new state.
    const sent = contents.sent.length;
    firstForwarders.get('model-library').onLoss('model-library stream failed: late');
    assert.equal(contents.sent.length, sent);
    desktop.backend.forwarders.get('model-library').onLoss('x'.repeat(5000));
    assert.equal(contents.sent.at(-1)[1].message.length, 1024, 'messages stay within UpdateStreamError');
    assert.deepEqual(desktop.counted('model-library'), counted(1, 1, 'running', 3));
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: a reload releases the previous page and the new page counts from zero', async () => {
  const desktop = await startStreamDesktop();
  try {
    const contents = desktop.harness.windows[0].webContents;
    for (const stream of UPDATE_STREAM_NAMES) {
      desktop.subscribe(stream);
      desktop.subscribe(stream);
    }
    desktop.reload();
    for (const stream of UPDATE_STREAM_NAMES) {
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'), `the reload released ${stream}`);
      assert.equal(desktop.running(stream), false, `${stream} stops until the new page subscribes`);
    }
    const reloadedPage = pageIdentity(2);
    for (const stream of UPDATE_STREAM_NAMES) {
      desktop.subscribe(stream, undefined, reloadedPage);
      assert.deepEqual(desktop.counted(stream), counted(1, 1, 'running'), 'the new page holds only its own count');
      assert.equal(desktop.owner.windowSubscriptions(stream, contents), 1);
      assert.equal(desktop.backend.starts.get(stream), 2, `${stream} restarts for the new page`);
    }
    for (const stream of UPDATE_STREAM_NAMES) {
      desktop.unsubscribe(stream, undefined, reloadedPage);
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'));
      assert.equal(desktop.running(stream), false, `the new page's last unsubscribe stops ${stream}`);
    }
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: several reloads leave only the newest page\'s subscriptions', async () => {
  const desktop = await startStreamDesktop();
  try {
    const contents = desktop.harness.windows[0].webContents;
    // Each page subscribes to every stream; the last one drops runtime-profile.
    const pages = [1, 2, 3, 4, 5].map(pageIdentity);
    for (const [index, page] of pages.entries()) {
      if (index > 0) desktop.reload();
      for (const stream of UPDATE_STREAM_NAMES) desktop.subscribe(stream, undefined, page);
      desktop.subscribe('model-download', undefined, page);
    }
    const newest = pages.at(-1);
    desktop.unsubscribe('runtime-profile', undefined, newest);
    for (const stream of UPDATE_STREAM_NAMES) {
      const expected = stream === 'model-download' ? 2 : stream === 'runtime-profile' ? 0 : 1;
      assert.equal(desktop.owner.windowSubscriptions(stream, contents), expected,
        `${stream} holds only the newest page's count after ${pages.length - 1} reloads`);
      assert.deepEqual(desktop.counted(stream),
        expected === 0 ? counted(0, 0, 'idle') : counted(expected, 1, 'running'));
      assert.equal(desktop.running(stream), expected > 0);
      assert.equal(desktop.backend.starts.get(stream), pages.length, `${stream} started once per page`);
    }
    desktop.unsubscribe('model-download', undefined, newest);
    desktop.unsubscribe('model-download', undefined, newest);
    assert.equal(desktop.running('model-download'), false, 'the newest page alone decides when a stream stops');
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: a new page that holds no subscriptions leaves every stream stopped', async () => {
  const desktop = await startStreamDesktop();
  try {
    const [window] = desktop.harness.windows;
    const lifecycleEvents = ['destroyed', 'render-process-gone', 'did-navigate'];
    const listenersBefore = lifecycleEvents.map((event) => window.contents.listenerCount(event));
    for (const stream of UPDATE_STREAM_NAMES) desktop.subscribe(stream);
    const forwarders = new Map(desktop.backend.forwarders);
    desktop.reload();
    for (const stream of UPDATE_STREAM_NAMES) {
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'));
      assert.equal(desktop.running(stream), false, `${stream} stops when the new page holds nothing`);
    }
    const sent = window.contents.sent.length;
    forwarders.get('model-library').onUpdate({ cursor: 'model-library:late' });
    assert.equal(window.contents.sent.length, sent, 'the stopped forwarder delivers nothing to the new page');
    assert.deepEqual(lifecycleEvents.map((event) => window.contents.listenerCount(event)), listenersBefore,
      'a page holding no subscriptions leaves no owner listener on the window');
    assert.equal(desktop.owner.windowSubscriptions('model-library', window.webContents), 0);
    assert.equal(desktop.backend.bridge.isRunning(), true, 'the backend outlives the page');
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: a late message from the replaced page cannot touch the new page', async () => {
  const desktop = await startStreamDesktop();
  try {
    const contents = desktop.harness.windows[0].webContents;
    const replaced = FIRST_PAGE;
    const current = pageIdentity(2);
    for (const stream of UPDATE_STREAM_NAMES) desktop.subscribe(stream, undefined, replaced);
    desktop.reload();
    for (const stream of UPDATE_STREAM_NAMES) desktop.subscribe(stream, undefined, current);
    for (const stream of UPDATE_STREAM_NAMES) {
      assert.throws(() => desktop.unsubscribe(stream, undefined, replaced), new RegExp(
        `^StreamSubscriptionRefusedError: The page releasing a ${stream} subscription was replaced by a navigation; ` +
        'its subscriptions were already released\\.$'));
      assert.throws(() => desktop.subscribe(stream, undefined, replaced), new RegExp(
        `^StreamSubscriptionRefusedError: The page subscribing to ${stream} updates was replaced by a navigation\\.$`));
      assert.deepEqual(desktop.counted(stream), counted(1, 1, 'running'), `the new page keeps its ${stream} count`);
      assert.equal(desktop.owner.windowSubscriptions(stream, contents), 1);
      assert.equal(desktop.running(stream), true);
    }
  } finally {
    desktop.dispose();
  }
});

test('desktop stream subscriptions: a same-document navigation keeps the page\'s counts', async () => {
  const desktop = await startStreamDesktop();
  try {
    const contents = desktop.harness.windows[0].webContents;
    for (const stream of UPDATE_STREAM_NAMES) desktop.subscribe(stream);
    // Hash and history navigations stay in the document: Electron reports them
    // as in-place navigations and never as `did-navigate`.
    contents.emit('did-start-navigation', {}, 'file:///app/index.html#models', true, true);
    contents.emit('did-navigate-in-page', {}, 'file:///app/index.html#models', true);
    for (const stream of UPDATE_STREAM_NAMES) {
      assert.deepEqual(desktop.counted(stream), counted(1, 1, 'running'), `${stream} keeps its count`);
      assert.equal(desktop.running(stream), true);
      desktop.unsubscribe(stream);
      assert.deepEqual(desktop.counted(stream), counted(0, 0, 'idle'), 'the same page still releases its own count');
    }
  } finally {
    desktop.dispose();
  }
});
