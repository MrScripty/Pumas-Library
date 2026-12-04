import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { createRequire } from 'node:module';
import test from 'node:test';

const require = createRequire(import.meta.url);
const {
  StreamSubscriptionOwner,
  StreamSubscriptionRefusedError,
  UPDATE_STREAMS,
} = require('../dist/stream-subscriptions.js');

function createContents() {
  const contents = new EventEmitter();
  contents.destroyed = false;
  contents.sent = [];
  contents.isDestroyed = () => contents.destroyed;
  contents.send = (channel, payload) => contents.sent.push([channel, payload]);
  return contents;
}

function createTransport() {
  const transport = {
    available: true,
    refuse: null,
    forwarders: new Map(),
    starts: 0,
    stops: 0,
    isAvailable: () => transport.available,
    start(stream, onUpdate, onLoss) {
      if (transport.refuse) throw new Error(transport.refuse);
      transport.starts += 1;
      transport.forwarders.set(stream, { onUpdate, onLoss });
    },
    stop(stream) {
      transport.stops += 1;
      transport.forwarders.delete(stream);
    },
  };
  return transport;
}

function createOwner() {
  const transport = createTransport();
  const warnings = [];
  const owner = new StreamSubscriptionOwner(transport, { warn: (message) => warnings.push(message) });
  return { owner, transport, warnings };
}

const state = (subscriptions, windows, transport, transportLosses = 0) =>
  ({ subscriptions, windows, transport, transportLosses });

test('every update stream starts idle and the model library is one of them', () => {
  const { owner, transport } = createOwner();
  assert.ok(UPDATE_STREAMS.includes('model-library'));
  for (const stream of UPDATE_STREAMS) assert.deepEqual(owner.state(stream), state(0, 0, 'idle'));
  assert.equal(transport.starts, 0, 'no stream runs without a subscriber');
});

test('two windows own their subscriptions independently', () => {
  const { owner, transport } = createOwner();
  const first = createContents();
  const second = createContents();
  owner.subscribe('model-download', first);
  owner.subscribe('model-download', first);
  owner.subscribe('model-download', second);
  assert.deepEqual(owner.state('model-download'), state(3, 2, 'running'));
  assert.equal(transport.starts, 1);

  first.emit('destroyed');
  assert.deepEqual(owner.state('model-download'), state(1, 1, 'running'), 'only the closed window is released');
  assert.equal(owner.windowSubscriptions('model-download', first), 0);
  assert.equal(first.listenerCount('destroyed') + first.listenerCount('render-process-gone'), 0);
  assert.throws(() => owner.unsubscribe('model-download', first), /This window holds no model-download subscription/);

  transport.forwarders.get('model-download').onUpdate({ cursor: 'd:1' });
  assert.deepEqual(second.sent, [['model-download:update', { cursor: 'd:1' }]]);
  assert.deepEqual(first.sent, [], 'a released window receives nothing');

  owner.unsubscribe('model-download', second);
  assert.deepEqual(owner.state('model-download'), state(0, 0, 'idle'));
  assert.equal(transport.stops, 1);
  assert.equal(second.listenerCount('destroyed'), 0, 'a window with no subscriptions keeps no listener');
});

test('a gone renderer process releases its window like a destroyed one', () => {
  const { owner, transport } = createOwner();
  const contents = createContents();
  owner.subscribe('status-telemetry', contents);
  contents.emit('render-process-gone');
  assert.deepEqual(owner.state('status-telemetry'), state(0, 0, 'idle'));
  assert.equal(transport.forwarders.size, 0);
  contents.emit('destroyed');
  assert.equal(transport.stops, 1, 'a second release is a no-op');
});

test('a refused start is not counted and its reason reaches the subscriber', () => {
  const { owner, transport } = createOwner();
  const contents = createContents();
  transport.refuse = 'serving status unavailable';
  assert.throws(() => owner.subscribe('serving-status', contents), (error) => {
    assert.ok(error instanceof StreamSubscriptionRefusedError);
    assert.equal(error.message, 'serving-status updates could not start: serving status unavailable');
    return true;
  });
  assert.deepEqual(owner.state('serving-status'), state(0, 0, 'idle'));
  assert.equal(contents.listenerCount('destroyed'), 0);

  contents.destroyed = true;
  assert.throws(() => owner.subscribe('serving-status', contents), /window subscribing to serving-status updates is closed/);
});

test('subscriptions made before the backend is ready wait for it, and a failed restart is reported', () => {
  const { owner, transport, warnings } = createOwner();
  const contents = createContents();
  transport.available = false;
  owner.subscribe('runtime-profile', contents);
  owner.subscribe('model-library', contents);
  assert.deepEqual(owner.state('runtime-profile'), state(1, 1, 'waiting-for-backend'));
  assert.equal(transport.starts, 0);

  transport.available = true;
  transport.refuse = 'stream endpoint missing';
  owner.backendReady();
  assert.deepEqual(owner.state('runtime-profile'), state(1, 1, 'waiting-for-backend', 1));
  assert.deepEqual(contents.sent, [
    ['model-library:error', { message: 'model-library updates could not restart: stream endpoint missing' }],
    ['runtime-profile:error', { message: 'runtime-profile updates could not restart: stream endpoint missing' }],
  ]);
  assert.equal(warnings.length, 2);

  transport.refuse = null;
  owner.backendReady();
  assert.deepEqual(owner.state('runtime-profile'), state(1, 1, 'running', 1));
  assert.deepEqual(owner.state('model-library'), state(1, 1, 'running', 1));
  assert.deepEqual(owner.state('model-download'), state(0, 0, 'idle'), 'unsubscribed streams stay idle');
});

test('a stopped forwarder can no longer deliver or report', () => {
  const { owner, transport } = createOwner();
  const contents = createContents();
  owner.subscribe('model-library', contents);
  const stale = transport.forwarders.get('model-library');
  owner.backendExited('the backend exited (code=1, signal=null)');
  owner.backendReady();
  const sent = contents.sent.length;
  stale.onUpdate({ cursor: 'old' });
  stale.onLoss('model-library stream ended');
  assert.equal(contents.sent.length, sent);
  assert.deepEqual(owner.state('model-library'), state(1, 1, 'running', 1));
});
