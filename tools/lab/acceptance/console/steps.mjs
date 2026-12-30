// What every step of the trial uses: how it fails, waits, runs a program and
// goes through a window with the keyboard.
import { execFileSync } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
import { flat } from './privacy.mjs';
import { serviceTabs } from './screens-inventory.mjs';

export class TrialError extends Error {}
export class ConsoleError extends Error {}
export class NotRun extends Error {}

export const contains = text => new RegExp(text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
export const exact = text => new RegExp(`^${contains(text).source}$`);

export function expiredLink(link) {
  const earlier = link.replace(/([?&]until=)\d+(&|$)/, (_, field, rest) => field + '1' + rest);
  if (earlier === link) throw new TrialError('The trial link does not have a usable validity date');
  return earlier;
}

export function operationIds(contract) {
  return new Set(Object.values(contract.paths).flatMap(path => Object.values(path))
    .map(operation => operation.operationId).filter(Boolean));
}

export function horizontalOverflow(bounds, width) {
  if (!bounds) return false;
  const [left, , span, height] = bounds;
  return span > 0 && height > 0 && left > -10000 && (left < -2 || left + span > width + 2);
}

export function contrastRatio(first, second) {
  const luminance = color => {
    const channel = offset => {
      const v = Number.parseInt(color.slice(offset, offset + 2), 16) / 255;
      return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    };
    return 0.2126 * channel(0) + 0.7152 * channel(2) + 0.0722 * channel(4);
  };
  const [a, b] = [luminance(first) + 0.05, luminance(second) + 0.05];
  return Math.max(a, b) / Math.min(a, b);
}

export async function until(description, check, { seconds = 22, ErrorType = ConsoleError } = {}) {
  const end = performance.now() + seconds * 1000;
  do {
    const value = await check();
    if (value) return value;
    await delay(200);
  } while (performance.now() < end);
  throw new ErrorType(description);
}

/** A matching length alone misses wrong keys and lost modifiers. */
export async function typeVerified({ name, text, masked, paces, type, read }) {
  for (const [retry, pace] of paces.entries()) {
    await type(pace);
    const matches = await until('Input has not settled', async () => {
      const observed = await read();
      return masked ? observed === null || observed === [...text].length : observed === text;
    }, { seconds: 2 }).catch(() => false);
    if (matches) return retry;
  }
  throw new TrialError(`Keyboard input in “${name}” could not be verified`);
}

export function command(program, args, options = {}) {
  let output;
  try {
    output = execFileSync(program, args, {
      encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 25_000, ...options,
    });
  } catch (error) {
    // The error has the command line and what it wrote. Only the name of the
    // step and the code of a refusal are safe to repeat.
    const step = program === 'xdotool' ? ` ${args[0]}` : '';
    const code = /"(?:apiCode|code)"\s*:\s*"([a-z_]{2,48})"/.exec(String(error.stderr ?? ''))?.[1];
    const why = error.code === 'ETIMEDOUT' ? 'it took too long' : code ?? `exit ${error.status}`;
    throw new TrialError(`Command failed: ${program.split('/').at(-1)}${step} (${why})`);
  }
  // There is none when it was not asked for.
  return (output ?? '').trim();
}

/** Goes on with Tab until the focus is on what is wanted. */
export async function tabTo(desk, name, wanted) {
  const focused = async () => (await desk.nodes()).filter(node => node.focused).at(-1);
  const id = node => node?.address.join(':');
  const seen = new Set();
  let focus = await focused();
  // It goes round twice: what is wanted may be switched on meanwhile.
  let rounds = 0;
  for (let attempt = 0; attempt < 170; attempt++) {
    if (focus && wanted(focus)) return focus;
    const before = id(focus);
    if (focus && seen.has(before)) {
      if (++rounds === 2) break;
      seen.clear();
    }
    seen.add(before);
    await desk.key('Tab');
    // A busy window still takes in what was typed before it moves the focus.
    // Only one that stays where it is has nowhere to go.
    const end = performance.now() + 3000;
    do {
      await delay(45);
      focus = await focused();
    } while (id(focus) === before && performance.now() < end);
  }
  throw new ConsoleError(`${name} could not be reached with Tab`);
}

const KIND = /^(?:Project|Machine|App|Action|Service|Database|Volume|Virtual machine|Address)$/;

/** A result says its name, sometimes its project, and what it is. */
export function isResult(said, name) {
  return said === name || (said.startsWith(`${name}, `) && KIND.test(said.slice(name.length + 2)));
}

/** Goes down the results of Find or do until the wanted one is chosen. */
export async function chooseResult(desk, name) {
  const results = async () => {
    const list = (await desk.nodes()).find(node => node.name === 'Find or do' && node.role === 'list box');
    return flat(list).filter(node => node.role === 'list item');
  };
  await until('Find or do did not offer the expected result',
    async () => (await results()).some(node => isResult(node.name, name)));
  // Things that are read later can come before what was already there.
  for (let step = 0; step < 40; step++) {
    const chosen = (await results()).find(node => node.selected);
    if (chosen && isResult(chosen.name, name)) return;
    await desk.key('Down');
    await until('Find or do did not go to the next result', async () => {
      const next = (await results()).find(node => node.selected);
      return next && next.name !== chosen?.name;
    }, { seconds: 5 });
  }
  throw new ConsoleError('The keyboard did not reach the expected result');
}

/** Opens a tab of a service from the keyboard, from whichever one it shows. */
export async function openServiceTab(desk, tab) {
  const tabs = async () => (await desk.nodes()).filter(node => node.role === 'page tab' && serviceTabs.includes(node.name));
  const selected = await until('The service panel did not expose a selected tab',
    async () => (await tabs()).find(node => node.selected));
  await desk.focus(selected.name, /tab/);
  const start = serviceTabs.indexOf(selected.name);
  const steps = (serviceTabs.indexOf(tab) - start + serviceTabs.length) % serviceTabs.length;
  for (let step = 1; step <= steps; step++) {
    const next = serviceTabs[(start + step) % serviceTabs.length];
    await desk.key('Right');
    await until(`The keyboard did not reach the ${next} service tab`,
      async () => (await tabs()).some(node => node.name === next && node.focused));
  }
  await desk.key('Return');
  await until(`The ${tab} service tab did not become selected`,
    async () => (await tabs()).some(node => node.name === tab && node.selected));
}
