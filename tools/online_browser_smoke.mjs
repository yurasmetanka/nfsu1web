#!/usr/bin/env node
// Exercise account transfer and the WebSocket identity gate without a browser/game.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const upstream = path.resolve(process.argv[2] ?? path.join(root, 'work/upstream/nfsu2-web'));
const require = createRequire(path.join(upstream, 'web/build.mjs'));
const esbuild = require('esbuild');
const missing = () => new DOMException('Not found', 'NotFoundError');
class Directory {
  kind = 'directory';
  files = new Map();
  async getDirectoryHandle(name, options = {}) {
    if (!this.files.has(name)) { if (!options.create) throw missing(); this.files.set(name, new Directory()); }
    const directory = this.files.get(name);
    if (directory.kind !== 'directory') throw new DOMException('Not a directory', 'TypeMismatchError');
    return directory;
  }
  async getFileHandle(name, options = {}) {
    if (!this.files.has(name)) {
      if (!options.create) throw missing();
      const file = { kind: 'file', bytes: new Uint8Array(),
        async getFile() { const blob = new Blob([this.bytes]); return { size: this.bytes.length, lastModified: 1, text: () => blob.text(), arrayBuffer: () => blob.arrayBuffer() }; },
        async createWritable() { return { write: async data => { this.bytes = typeof data === 'string' ? new TextEncoder().encode(data) : new Uint8Array(data); }, close: async () => {} }; } };
      this.files.set(name, file);
    }
    return this.files.get(name);
  }
  async removeEntry(name) { if (!this.files.delete(name)) throw missing(); }
  async *entries() { yield* this.files.entries(); }
}
const directory = new Directory();
const requests = [];
const credential = 'a'.repeat(64);
const context = vm.createContext({ console, Uint8Array, Uint32Array, Int32Array, Float64Array, DataView, ArrayBuffer,
  SharedArrayBuffer, Atomics, WebAssembly, Blob, TextEncoder, TextDecoder, DOMException, URL, AbortSignal,
  setTimeout, clearTimeout, setInterval, clearInterval, performance,
  location: { href: 'https://example.test/', protocol: 'https:', host: 'example.test' },
  navigator: { storage: { getDirectory: async () => directory } },
  fetch: async (url, options) => {
    const body = JSON.parse(options.body); requests.push({ url, body });
    return { ok: true, json: async () => ({ player_id: 7, name: 'Racer_2', ...(!body.credential ? { credential } : {}) }) };
  }, WebSocket: { OPEN: 1 },
});
async function load(relative, extra = '') {
  const filename = path.join(upstream, 'web/src', relative);
  const result = await esbuild.build({ stdin: { contents: await readFile(filename, 'utf8') + extra,
    resolveDir: path.dirname(filename), loader: 'ts' }, bundle: true, write: false, platform: 'node', format: 'cjs', logLevel: 'silent' });
  context.module = { exports: {} }; context.exports = context.module.exports;
  vm.runInContext(`(function(){${result.outputFiles[0].text}\n})()`, context);
  return context.module.exports;
}
const fs = await load('app/savefs.ts');
const online = await load('app/online.ts');
const saves = await load('app/saves-ui.ts');
await fs.writeFile('source', 'settings.ini', '');
await fs.writeFile('source', 'nfsu1/Racer.ugd', new Uint8Array([1, 2, 3]));
const identity = await online.ensureIdentity('source', 'Racer');
assert.equal(identity.name, 'Racer_2');
assert.equal(identity.credential, credential);
await online.ensureIdentity('source', 'Racer');
assert.equal(requests.at(-1).body.credential, credential, 'existing credential must authenticate, never create another account');
const full = await saves.exportSaves('source');
const restore = await saves.readBackup(full.zip, full.name);
await saves.restoreSaves('destination', restore);
assert.equal((await online.readIdentity('destination', 'Racer')).credential, credential);
const shared = await saves.exportSaves('source', false);
const sharedRestore = await saves.readBackup(shared.zip, shared.name);
assert.ok(!sharedRestore.entries.some(entry => entry.path.includes('/.online/')), 'sharing export must omit credentials');
await saves.restoreSaves('shared', sharedRestore);
assert.equal(await online.readIdentity('shared', 'Racer'), null);

// Profile-only copies preserve their identity and merge the target's profile index.
const { zip } = await load('app/zip.ts');
const profileZip = zip(restore.entries.filter(e => e.path.startsWith('nfsu1/')).map(e => ({ name: e.path, data: e.data })));
const profileRestore = await saves.readBackup(profileZip, 'profile.zip');
await fs.writeFile('merged', 'nfsu1/Other.ugd', new Uint8Array([4]));
await saves.addProfiles(fs.filesOf('merged'), profileRestore);
assert.equal((await online.readIdentity('merged', 'Racer')).credential, credential);
assert.deepEqual(Array.from(await fs.listProfiles('merged'), p => p.name).sort(), ['Other', 'Racer']);

// An I/O error or malformed existing file must not silently create a replacement identity.
await fs.writeFile('broken', online.identityPath('Racer'), '{}');
const count = requests.length;
await assert.rejects(online.ensureIdentity('broken', 'Racer'), /invalid/);
assert.equal(requests.length, count);

const { Link } = await load('net/index.ts', '\nexport { Link };');
const memory = new WebAssembly.Memory({ initial: 128 });
new Uint8Array(memory.buffer, 0x7588c4, 13).set(new TextEncoder().encode('Racer'));
const messages = [];
const ws = { readyState: 1, send: message => messages.push(JSON.parse(message)), close() {} };
const link = new Link({ memory }, { saveDir: 'source' });
link.ws = ws;
assert.equal(link.identityReady(true), false, 'online frames wait for identity');
for (let tries = 0; tries < 50 && !messages.length; tries++) await new Promise(resolve => setTimeout(resolve, 2));
assert.equal(messages[0].credential, credential);
assert.equal(link.identityReady(true), false, 'HTTP success alone must not release frames');
link.control({ t: 'identity', player_id: 7, name: 'Racer_2' });
assert.equal(link.identityReady(true), true);
assert.equal(online.activeProfile(memory), 'Racer', 'career name must not change');
assert.equal(new TextDecoder().decode(new Uint8Array(memory.buffer, 0x734718, 7)), 'Racer_2');
assert.ok(!new TextDecoder().decode(new Uint8Array(memory.buffer)).includes(credential), 'secret must stay outside guest memory');
link.close();
console.log('Online account export/import, sharing, profile merge and authenticated-frame gate smoke passed. No browser or game was launched.');
