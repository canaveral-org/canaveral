// Opens the Console, and says so when it cannot go on.
import initialize, { start } from './console.js';

const FONTS = ['IBMPlexSans-Regular', 'IBMPlexSans-Medium', 'IBMPlexSans-SemiBold', 'IBMPlexMono-Regular'];
const RELOADED = 'canaveral/reloaded';
const notice = document.querySelector('#notice');
const button = notice.querySelector('button');
const here = name => new URL(name, import.meta.url);
let stopped = false;

button.addEventListener('click', () => location.reload());

function say(text) {
  notice.querySelector('p').textContent = text;
  notice.setAttribute('role', 'alert');
  button.hidden = false;
  notice.hidden = false;
  button.focus();
}

function stop(text) {
  if (stopped) return;
  stopped = true;
  say(text);
}

// The browser takes the graphics away after a driver fault or a long sleep, and
// the Console cannot draw again without a new page. The place and the changes
// that wait are kept, so it reloads by itself, unless that just happened.
function lostGraphics() {
  if (stopped) return;
  let last = 0;
  try {
    last = Number(sessionStorage.getItem(RELOADED));
    sessionStorage.setItem(RELOADED, String(Date.now()));
  } catch { last = Date.now(); }
  if (Date.now() - last > 60_000) {
    stopped = true;
    location.reload();
  } else {
    stop('The graphics of this browser stopped. Reload to go on where you were.');
  }
}

document.addEventListener('webglcontextlost', lostGraphics, true);
if (globalThis.GPUAdapter) {
  const { requestDevice } = GPUAdapter.prototype;
  GPUAdapter.prototype.requestDevice = async function (...options) {
    const device = await requestDevice.apply(this, options);
    // "destroyed" is the page itself letting go of it.
    device.lost.then(({ reason }) => { if (reason !== 'destroyed') lostGraphics(); });
    return device;
  };
}

const crashed = error => {
  if (error instanceof WebAssembly.RuntimeError) stop('The Console stopped because of a fault. Reload to go on where you were.');
};
addEventListener('error', event => crashed(event.error));
addEventListener('unhandledrejection', event => crashed(event.reason));

async function font(name) {
  const response = await fetch(here(`${name}.ttf`));
  if (!response.ok) throw new Error(`${name} answered ${response.status}.`);
  return new Uint8Array(await response.arrayBuffer());
}

function canDraw() {
  return Boolean(navigator.gpu || document.createElement('canvas').getContext('webgl2'));
}

try {
  if (!canDraw()) {
    stop('This browser cannot draw the Console. Turn on hardware acceleration in its settings, or use another browser.');
  } else {
    const [fonts] = await Promise.all([Promise.all(FONTS.map(font)), initialize({ module_or_path: here('console_bg.wasm') })]);
    // Graphics that never start also never answer. Slow ones still can.
    const slow = setTimeout(() => {
      if (!stopped) say('The graphics of this browser take long to start. Reload, or use another browser.');
    }, 20_000);
    start(fonts, problem => {
      clearTimeout(slow);
      if (problem) {
        console.error(problem);
        stop('This browser could not start the graphics of the Console. Reload, or use another browser.');
      } else if (!stopped) {
        notice.hidden = true;
      }
    });
  }
} catch (error) {
  console.error(error);
  stop('The Console could not open. Check the connection to the cluster and reload.');
}
