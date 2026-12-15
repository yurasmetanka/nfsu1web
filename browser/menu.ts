import { mountKeyboardControls } from './keyboard';
import { markTouch, mountTouchSettings, noPinchZoom, touchFirst } from './touch';

/** Page navigation stays outside the game canvas and its input handlers. */
export function mountMenu() {
  markTouch();
  noPinchZoom();
  const buttons = [...document.querySelectorAll<HTMLButtonElement>('[data-screen]')];
  const screens = [...document.querySelectorAll<HTMLElement>('[data-menu-screen]')];
  const show = (name: string) => {
    for (const screen of screens) screen.hidden = screen.dataset.menuScreen !== name;
    for (const button of buttons) {
      const selected = button.dataset.screen === name;
      button.classList.toggle('selected', selected);
      if (selected) button.setAttribute('aria-current', 'page');
      else button.removeAttribute('aria-current');
    }
    document.body.dataset.screen = name;
  };
  buttons.forEach(button => button.addEventListener('click', () => show(button.dataset.screen!)));
  // Loading errors and the retry action must stay visible even from Options.
  new MutationObserver(() => {
    if (document.body.dataset.phase === 'error') show('play');
  }).observe(document.body, { attributes: true, attributeFilter: ['data-phase'] });
  const kbRoot = document.querySelector<HTMLElement>('#keyboard-controls');
  let touchRoot = document.querySelector<HTMLElement>('#touch-controls');
  if (!touchRoot && kbRoot?.parentElement) {
    touchRoot = document.createElement('div');
    touchRoot.id = 'touch-controls';
    kbRoot.parentElement.insertBefore(touchRoot, kbRoot);
  }
  mountTouchSettings(touchRoot);
  if (kbRoot) mountKeyboardControls(kbRoot);
  mountControllerSettings();
  watchControllers();
  initPwaInstall();
  show('play');
}

/** Keep controller options beside keyboard bindings, even though settings load later. */
function mountControllerSettings(): void {
  const source = document.querySelector<HTMLElement>('#settings-body');
  const target = document.querySelector<HTMLElement>('#controller-settings');
  if (!source || !target) return;
  const move = () => {
    for (const group of source.querySelectorAll<HTMLElement>(':scope > .group')) {
      if (group.querySelector('h3')?.textContent?.trim() === 'Controller') target.replaceChildren(group);
    }
  };
  new MutationObserver(move).observe(source, { childList: true, subtree: true });
  move();
}

/** Browsers report a controller to a page only once the page uses the Gamepad API and a
 * button is pressed after that.  The game's own poller starts with the game, and the game
 * looks for controllers as it starts, so a button pressed on this screen would go unseen
 * and the controller would show up only after the game had started.  Watch from page load
 * and show the controller here, so a press before Start counts.  The line stays hidden
 * while Controls → Controller is Off, and on a touch screen until a controller appears. */
function watchControllers(): void {
  if (typeof navigator.getGamepads !== 'function') return;
  const strip = document.querySelector<HTMLElement>('#screen-play .screen-strip');
  let note: HTMLSpanElement | null = null;
  if (strip) {
    note = document.createElement('span');
    note.className = 'pad-status';
    strip.append(note);
  }
  const padOff = () =>
    document.querySelector<HTMLInputElement>('input[name="set-gamepad"]:checked')?.value === 'off';
  const update = () => {
    if (!note) return;
    let pads: Gamepad[] = [];
    try {
      pads = [...navigator.getGamepads()].filter((g): g is Gamepad => !!g && g.connected);
    } catch { /* a permissions policy can block the Gamepad API */ }
    // the controller the game will use: the first with the standard mapping
    const pad = pads.find(g => g.mapping === 'standard') ?? pads[0];
    const name = pad?.id.replace(/\s*\(.*$/, '').trim();
    note.textContent = name ? `Controller ready: ${name}` : 'Controller: press any button to connect';
    note.classList.toggle('ready', !!name);
    note.hidden = padOff() || (!name && touchFirst());
  };
  addEventListener('gamepadconnected', update);
  addEventListener('gamepaddisconnected', update);
  // The setting is rendered (and re-rendered) after the settings file loads.
  addEventListener('change', update);
  const settings = document.querySelector<HTMLElement>('#controller-settings');
  if (settings) new MutationObserver(update).observe(settings, { childList: true, subtree: true });
  update();
}

function initPwaInstall(): void {
  let deferredInstall: any = null;
  window.addEventListener('beforeinstallprompt', (e: Event) => {
    e.preventDefault();
    deferredInstall = e;
    const btn = document.querySelector<HTMLButtonElement>('#pwa-install-btn');
    if (btn) {
      btn.style.display = 'inline-flex';
      btn.onclick = async () => {
        if (!deferredInstall) return;
        deferredInstall.prompt();
        const choice = await deferredInstall.userChoice;
        if (choice.outcome === 'accepted') btn.style.display = 'none';
        deferredInstall = null;
      };
    }
  });
}
