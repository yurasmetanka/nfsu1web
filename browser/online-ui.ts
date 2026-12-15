import { listProfiles } from './savefs';
import { identityResetOffered, readIdentity, RESET_IDENTITY_HINT } from './online';

const modes = ['Overall', 'Circuit', 'Sprint', 'Drag', 'Drift'];

/** Public community pages and the selected save's private records/report form. */
export function mountOnlinePanel(saveDir: string): void {
  const root = document.querySelector<HTMLElement>('#online-panel');
  if (!root) return;
  const news = root.querySelector<HTMLElement>('#online-news')!;
  const board = root.querySelector<HTMLElement>('#online-board')!;
  const mode = root.querySelector<HTMLSelectElement>('#online-mode')!;
  const profiles = root.querySelector<HTMLSelectElement>('#online-profile')!;
  const stats = root.querySelector<HTMLElement>('#online-stats')!;
  const records = root.querySelector<HTMLElement>('#online-records')!;
  const form = root.querySelector<HTMLFormElement>('#online-report')!;
  const message = root.querySelector<HTMLElement>('#online-report-status')!;
  let personalGeneration = 0, boardGeneration = 0;
  let publicLoaded = false;

  async function api(path: string, credential?: string, body?: unknown): Promise<any> {
    const response = await fetch(`/api/online/${path}`, { cache: 'no-store',
      method: body === undefined ? 'GET' : 'POST', headers: {
        ...(credential ? { Authorization: `Bearer ${credential}` } : {}),
        ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
      }, ...(body !== undefined ? { body: JSON.stringify(body) } : {}) });
    const value = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(typeof value.error === 'string' ? value.error : 'Online service unavailable.');
    return value;
  }
  const errorText = (error: unknown) => error instanceof Error ? error.message : 'Online service unavailable.';
  const element = (tag: string, text: string) => { const e = document.createElement(tag); e.textContent = text; return e; };

  async function loadNews(): Promise<void> {
    try {
      const entries = await api('news'); news.replaceChildren();
      if (!Array.isArray(entries) || !entries.length) { news.textContent = 'No news yet.'; return; }
      for (const entry of entries) {
        const article = document.createElement('article');
        article.append(element('h3', entry.title), element('p', entry.body)); news.append(article);
      }
    } catch (error) { news.textContent = errorText(error); }
  }
  async function loadBoard(): Promise<void> {
    const generation = ++boardGeneration;
    board.textContent = 'Loading…';
    try {
      const entries = await api(`leaderboard?mode=${encodeURIComponent(mode.value)}`);
      if (generation !== boardGeneration) return;
      board.replaceChildren();
      if (!Array.isArray(entries) || !entries.length) { board.textContent = 'No ranked results yet.'; return; }
      const table = document.createElement('table');
      const header = document.createElement('tr');
      for (const title of ['Rank', 'Player', 'Races', 'Wins', 'DNFs']) header.append(element('th', title));
      const head = document.createElement('thead'); head.append(header); table.append(head);
      const body = document.createElement('tbody');
      for (const [index, entry] of entries.entries()) {
        const row = document.createElement('tr');
        for (const value of [index + 1, entry.name, entry.races, entry.wins, entry.dnfs]) row.append(element('td', String(value)));
        body.append(row);
      }
      table.append(body); board.append(table);
    } catch (error) { if (generation === boardGeneration) board.textContent = errorText(error); }
  }
  async function loadPersonal(): Promise<void> {
    const generation = ++personalGeneration;
    stats.textContent = ''; records.replaceChildren();
    const profile = profiles.value;
    if (!profile) { stats.textContent = 'Create a driver profile in the game to get started.'; return; }
    try {
      const identity = await readIdentity(saveDir, profile);
      if (generation !== personalGeneration) return;
      if (!identity) { stats.textContent = 'Enter Online in the game to start recording results.'; return; }
      if (identityResetOffered(saveDir, profile)) { stats.textContent = RESET_IDENTITY_HINT; return; }
      const [summary, bests] = await Promise.all([api('stats', identity.credential), api('records', identity.credential)]);
      if (generation !== personalGeneration) return;
      stats.textContent = `${identity.name}: ${summary.races} races · ${summary.wins} wins · ${summary.losses} losses · ${summary.dnfs} DNFs`;
      if (!Array.isArray(bests) || !bests.length) { records.textContent = 'No personal records yet.'; return; }
      const list = document.createElement('ul');
      for (const best of bests) list.append(element('li', formatRecord(best)));
      records.append(list);
    } catch (error) { if (generation === personalGeneration) stats.textContent = errorText(error); }
  }
  async function refresh(): Promise<void> {
    const selected = profiles.value;
    try {
      const entries = await listProfiles(saveDir);
      profiles.replaceChildren();
      for (const profile of entries) {
        const option = document.createElement('option'); option.value = profile.name; option.textContent = profile.name; profiles.append(option);
      }
      if (entries.some(p => p.name === selected)) profiles.value = selected;
      await loadPersonal();
    } catch (error) { stats.textContent = errorText(error); }
    if (!publicLoaded) { publicLoaded = true; await Promise.all([loadNews(), loadBoard()]); }
  }
  form.onsubmit = event => {
    event.preventDefault();
    const button = form.querySelector<HTMLButtonElement>('button[type="submit"]')!;
    if (button.disabled || !form.reportValidity()) return;
    button.disabled = true; message.textContent = '';
    void (async () => {
      try {
        const identity = profiles.value ? await readIdentity(saveDir, profiles.value) : null;
        if (!identity) throw new Error('Connect this profile to Online before sending a report.');
        const fields = new FormData(form);
        const result = await api('report', identity.credential, { target_name: fields.get('target_name'), reason: fields.get('reason') });
        message.textContent = `Report #${result.id} sent.`; form.reset();
      } catch (error) { message.textContent = errorText(error); }
      finally { button.disabled = false; }
    })();
  };
  mode.onchange = () => { void loadBoard(); };
  profiles.onchange = () => { void loadPersonal(); };
  root.querySelector<HTMLButtonElement>('#online-refresh')!.onclick = () => { publicLoaded = false; void refresh(); };
  document.querySelector('[data-screen="online"]')?.addEventListener('click', () => { void refresh(); });
}

function formatRecord(record: any): string {
  const mode = modes[Number(record.mode)] ?? 'Race';
  const track = String(record.track ?? record.track_id ?? 'Track');
  const time = Number(record.best_time_ms ?? record.time_ms ?? 0);
  const score = Number(record.best_score ?? record.score ?? 0);
  return `${mode} · ${track}${time ? ` · ${(time / 1000).toFixed(3)} s` : ''}${score ? ` · ${score.toLocaleString()} points` : ''}`;
}
