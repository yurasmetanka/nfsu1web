#!/usr/bin/env node
// Exercise the actual browser poller with Gamepad API stubs, without a browser.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const upstream = path.resolve(process.argv[2] ?? path.join(root, 'work/upstream/nfsu2-web'));
const require = createRequire(path.join(upstream, 'web/build.mjs'));
const result = await require('esbuild').build({
  stdin: {
    contents: "export * from './gamepad'; export * from './proto';",
    loader: 'ts', resolveDir: path.join(upstream, 'web/src/input'),
  },
  bundle: true, write: false, platform: 'node', format: 'cjs', target: 'es2022',
});
let devices = [], presses = 0, nowMs = 1000;
const listeners = new Map();
const context = vm.createContext({
  module: { exports: {} },
  navigator: { platform: 'MacIntel', getGamepads: () => devices },
  document: { visibilityState: 'visible' },
  performance: { now: () => nowMs },
  addEventListener: (type, fn) => listeners.set(type, fn),
  removeEventListener: type => listeners.delete(type),
});
vm.runInContext(result.outputFiles[0].text, context);
const p = context.module.exports;
const buffer = new SharedArrayBuffer(32768), base = 64;
const header = new Int32Array(buffer, base, 64), bytes = new Uint8Array(buffer);
const axes = new Float32Array(buffer, base + p.IM_PAD_AXIS * 4, 6);
const pad = new p.PadPoller(header, bytes, base, () => presses++, () => {});

// Chrome may first expose the controller after the game has already started.
pad.poll();
assert.equal(header[p.IM_PAD_CONNECTED], 0);
const xbox = {
  id: 'Xbox Wireless Controller (STANDARD GAMEPAD Vendor: 045e Product: 0b13)',
  index: 2, connected: true, mapping: 'standard', axes: [0, 0, 0, 0],
  buttons: Array.from({ length: 17 }, () => ({ pressed: false, value: 0 })),
};
devices = [null, null, xbox];
xbox.buttons[0] = { pressed: true, value: 1 };
listeners.get('gamepadconnected')({ gamepad: xbox });
assert.equal(header[p.IM_PAD_CONNECTED], 1);
assert.equal(header[p.IM_PAD_FAMILY], p.PADF_XBOX);
assert.equal(header[p.IM_PAD_BUTTONS], 1 << p.PAD_A);
assert.equal(presses, 1);
assert.equal(pad.current(), 'Xbox Wireless Controller');
assert.equal(axes[p.PAD_AXIS_RT], 0);
assert.equal(axes[p.PAD_AXIS_LT], 0);

xbox.buttons[0] = { pressed: false, value: 0 };
xbox.buttons[7] = { pressed: true, value: 0.75 };
xbox.buttons[6] = { pressed: true, value: 0.5 };
xbox.axes[0] = -0.5;
pad.poll();
assert.equal(header[p.IM_PAD_BUTTONS], 0);
assert.equal(axes[p.PAD_AXIS_LX], -0.5);
assert.equal(axes[p.PAD_AXIS_RT], 0.75);
assert.equal(axes[p.PAD_AXIS_LT], 0.5);

// A released trigger must publish zero even if the other inputs stay still.
xbox.buttons[7] = { pressed: false, value: 0 };
pad.poll();
assert.equal(axes[p.PAD_AXIS_RT], 0);
assert.equal(axes[p.PAD_AXIS_LT], 0.5);

// Fresh Gamepad/actuator snapshots must not restart the motors every frame.
const effects = [];
let resets = 0;
const snapshot = () => ({
  ...xbox,
  vibrationActuator: {
    playEffect(type, values) { effects.push({ type, ...values }); return Promise.resolve('complete'); },
    reset() { resets++; return Promise.resolve(); },
  },
});
header[p.IM_RUMBLE_ENABLED] = 2;
header[p.IM_RUMBLE_STRONG] = 40000;
header[p.IM_RUMBLE_WEAK] = 20000;
function rumbleFrame(dt = 10) {
  nowMs += dt;
  header[p.IM_RUMBLE_SEQ]++;
  devices = [null, null, snapshot()];
  pad.poll();
}
rumbleFrame();
for (let i = 0; i < 5; i++) rumbleFrame();
assert.equal(effects.length, 1);
rumbleFrame();
assert.equal(effects.length, 2);
assert.equal(effects[0].duration, 120);
assert.equal(effects[0].strongMagnitude, 40000 / 65535);
assert.equal(resets, 0);
assert.equal(pad.vibration(), true);

// The in-game Off choice stops current feedback but keeps hardware capability.
header[p.IM_RUMBLE_ENABLED] = 1;
rumbleFrame();
assert.equal(resets, 1);
assert.equal(effects.length, 2);
assert.equal(header[p.IM_PAD_RUMBLE], 1);
assert.equal(pad.vibration(), false);
header[p.IM_RUMBLE_ENABLED] = 2;
rumbleFrame();
assert.equal(effects.length, 3);
context.document.visibilityState = 'hidden';
rumbleFrame();
assert.equal(resets, 2);
context.document.visibilityState = 'visible';
rumbleFrame();
assert.equal(effects.length, 4);
nowMs += 200; // Runtime stopped publishing: the motors must stop as well.
pad.poll();
assert.equal(resets, 3);

// Unplugging while accelerating/steering releases every input in the mailbox.
xbox.buttons[7] = { pressed: true, value: 1 };
xbox.buttons[9] = { pressed: true, value: 1 };
pad.poll();
devices = [];
listeners.get('gamepaddisconnected')({ gamepad: xbox });
assert.equal(header[p.IM_PAD_CONNECTED], 0);
assert.equal(header[p.IM_PAD_BUTTONS], 0);
assert.deepEqual([...axes], [0, 0, 0, 0, 0, 0]);
assert.equal(header[p.IM_PAD_SEQ] & 1, 0);
pad.dispose();
assert.equal(listeners.size, 0);
assert.equal(pad.vibration(), true);
console.log('PASS: Xbox mailbox input, stable rumble scheduling, in-game vibration state, visibility and stale-effect stop (stubbed Gamepad API; no gameplay).');
