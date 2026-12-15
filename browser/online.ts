import { readBytes, removePath, writeFile } from './savefs';

export interface OnlineIdentity {
  version: 1;
  profile: string;
  player_id: number;
  name: string;
  credential: string;
}

export const ONLINE_DIRECTORY = 'nfsu1/.online/';
export const identityPath = (profile: string) => `${ONLINE_DIRECTORY}${encodeURIComponent(profile.toLowerCase())}.json`;
const pending = new Map<string, Promise<OnlineIdentity>>();
const identityKey = (saveDir: string, profile: string) => `${saveDir}/${profile.toLowerCase()}`;

/** A refused Online request; `code` is the server's machine-readable reason (e.g. `invalid_credential`, `restricted`, `throttled`). */
export class OnlineError extends Error {
  constructor(message: string, readonly code: string | undefined, readonly status: number) {
    super(message);
    this.name = 'OnlineError';
  }
}

export const RESET_IDENTITY_HINT = 'This server no longer recognizes the Online account of this profile. ' +
  'Use Reset Online identity under Saves to create a new one.';

// Profiles whose last conclusive identity attempt was `invalid_credential`
// (this server has no such account). In memory only: a reload asks again.
const unknownAccounts = new Set<string>();
const identityListeners = new Set<() => void>();
function setUnknownAccount(key: string, unknown: boolean): void {
  if (unknownAccounts.has(key) === unknown) return;
  if (unknown) unknownAccounts.add(key); else unknownAccounts.delete(key);
  for (const listener of identityListeners) listener();
}
/** The server accepted this profile's credential. */
export function markIdentityAccepted(saveDir: string, profile: string): void { setUnknownAccount(identityKey(saveDir, profile), false); }
/** The server refused it. Only `invalid_credential` offers a reset; a ban (`restricted`) withdraws the offer;
 *  transient refusals (`throttled`, no code) leave the state as it was. */
export function markIdentityRejected(saveDir: string, profile: string, code: string | undefined): void {
  if (code === 'invalid_credential') setUnknownAccount(identityKey(saveDir, profile), true);
  else if (code === 'restricted') setUnknownAccount(identityKey(saveDir, profile), false);
}
export const identityResetOffered = (saveDir: string, profile: string) => unknownAccounts.has(identityKey(saveDir, profile));
export function onIdentityStateChange(listener: () => void): () => void {
  identityListeners.add(listener);
  return () => { identityListeners.delete(listener); };
}

export async function readIdentity(saveDir: string, profile: string): Promise<OnlineIdentity | null> {
  let text: string;
  try { text = new TextDecoder().decode(await readBytes(saveDir, identityPath(profile))); }
  catch (error) { if (error instanceof DOMException && error.name === 'NotFoundError') return null; throw error; }
  let value: OnlineIdentity;
  try { value = JSON.parse(text); } catch { throw new Error('The online identity file is damaged. Restore a save backup.'); }
  if (!value || value.version !== 1 || typeof value.profile !== 'string' || value.profile.toLowerCase() !== profile.toLowerCase() ||
      !Number.isSafeInteger(value.player_id) || typeof value.name !== 'string' ||
      typeof value.credential !== 'string' || !/^[0-9a-f]{64}$/.test(value.credential))
    throw new Error('The online identity file is invalid. Restore a save backup.');
  return value;
}

async function request(path: string, body: unknown, credential?: string): Promise<any> {
  const response = await fetch(`/api/online/${path}`, {
    method: 'POST', cache: 'no-store', headers: { 'Content-Type': 'application/json',
      ...(credential ? { Authorization: `Bearer ${credential}` } : {}) }, body: JSON.stringify(body),
  });
  const value = await response.json().catch(() => ({}));
  if (!response.ok) throw new OnlineError(typeof value.error === 'string' ? value.error : `Online service unavailable (${response.status}).`,
    typeof value.code === 'string' ? value.code : undefined, response.status);
  return value;
}

function withLock<T>(name: string, task: () => Promise<T>): Promise<T> {
  const locks = (globalThis.navigator as Navigator | undefined)?.locks;
  // The callback's promise is adopted, so the result is a Promise<T> at runtime.
  return locks ? locks.request(name, task) as Promise<T> : task();
}

/** One credential per career profile; the original game save is never rewritten. */
export function ensureIdentity(saveDir: string, profile: string): Promise<OnlineIdentity> {
  const key = identityKey(saveDir, profile);
  const existing = pending.get(key);
  if (existing) return existing;
  // Serialize across tabs too: two tabs both finding no file would each
  // create a player, and the losing write would orphan one account.
  const job = withLock(`nfsu1-online:${key}`, async () => {
    const saved = await readIdentity(saveDir, profile);
    let value: any;
    try { value = await request('identity', { name: profile, ...(saved ? { credential: saved.credential } : {}) }); }
    catch (error) {
      if (!saved || !(error instanceof OnlineError)) throw error;
      markIdentityRejected(saveDir, profile, error.code);
      throw error.code === 'invalid_credential' ? new OnlineError(RESET_IDENTITY_HINT, error.code, error.status) : error;
    }
    const identity: OnlineIdentity = { version: 1, profile, player_id: value.player_id, name: value.name,
      credential: value.credential ?? saved?.credential };
    if (!Number.isSafeInteger(identity.player_id) || typeof identity.name !== 'string' ||
        typeof identity.credential !== 'string' || !/^[0-9a-f]{64}$/.test(identity.credential))
      throw new Error('The online service returned an invalid identity.');
    await writeFile(saveDir, identityPath(profile), JSON.stringify(identity));
    markIdentityAccepted(saveDir, profile);
    return identity;
  });
  pending.set(key, job);
  void job.finally(() => pending.delete(key)).catch(() => {});
  return job;
}

/** Forget an account this server no longer has; the next connection creates a new one. Never for a ban. */
export async function resetIdentity(saveDir: string, profile: string): Promise<void> {
  const key = identityKey(saveDir, profile);
  if (!unknownAccounts.has(key)) throw new Error('Only an Online account this server no longer recognizes can be reset.');
  await withLock(`nfsu1-online:${key}`, () => removePath(saveDir, identityPath(profile)));
  setUnknownAccount(key, false);
}

export async function renameOnline(saveDir: string, profile: string, name: string): Promise<OnlineIdentity> {
  const identity = await ensureIdentity(saveDir, profile);
  const value = await request('rename', { name }, identity.credential);
  if (typeof value.name !== 'string') throw new Error('The online service returned an invalid name.');
  identity.name = value.name;
  await writeFile(saveDir, identityPath(profile), JSON.stringify(identity));
  return identity;
}

/** PC 1.4 active profile, independent of the online-name buffers. */
export function activeProfile(memory: WebAssembly.Memory): string {
  const bytes = new Uint8Array(memory.buffer, 0x7588c4, 13);
  let name = '';
  for (const ch of bytes) { if (!ch) break; if (ch >= 32 && ch < 127) name += String.fromCharCode(ch); }
  return name;
}

/** Keep game protocol requests aligned with the server-assigned persona. */
export function setOnlineName(memory: WebAssembly.Memory, name: string): void {
  if (!/^[A-Za-z0-9_-]{1,12}$/.test(name)) throw new Error('The online service returned an invalid name.');
  for (const [address, size] of [[0x734dc4, 17], [0x734dd8, 17], [0x7346d8, 32], [0x7346f8, 32],
    [0x734718, 33], [0x730188, 64], [0x777c90, 32]]) {
    const bytes = new Uint8Array(memory.buffer, address, size);
    bytes.fill(0);
    for (let i = 0; i < name.length; i++) bytes[i] = name.charCodeAt(i);
  }
}
