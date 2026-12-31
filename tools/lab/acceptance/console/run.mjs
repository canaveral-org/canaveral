import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { accounts } from './accounts.mjs';
import { clusters } from './clusters.mjs';
import { looks } from './looks.mjs';
import { ConsoleError, Desktop, NotRun, TrialError } from './desktop.mjs';
import { packageTrial, upgrade } from './package.mjs';
import { evidence, groups } from './results.mjs';
import { screens } from './screens.mjs';
import { services } from './services.mjs';
import { trouble } from './trouble.mjs';

const runners = { accounts, clusters, looks, screens, services, trouble, upgrade, package: packageTrial };
const [group, display] = process.argv.slice(2);
if (!Object.hasOwn(runners, group) || !groups[group].displays.includes(display)) {
  throw new Error('Unsupported Console group or display');
}

const work = mkdtempSync(join(process.env.CVL_TEST_TMP ?? process.env.RUNNER_TEMP ?? tmpdir(), 'console-desk-'));
const [protocol, setting] = display.split('-');
const desk = new Desktop(protocol, work, process.env.CVL_DESK_ARTIFACTS);
const recorded = new Set();

async function check(box, run) {
  if (recorded.has(box)) throw new TrialError('Duplicate Console box');
  let result;
  try {
    result = await run();
  } catch (error) {
    if (error instanceof NotRun) result = { status: 'not run', cause: 'trial', reason: error.message };
    else if (error instanceof ConsoleError) result = { status: 'failed', cause: 'console', reason: error.message };
    else if (error instanceof TrialError) result = { status: 'failed', cause: 'trial', reason: error.message };
    else result = { status: 'failed', cause: 'trial', reason: 'An unexpected trial error stopped this check' };
  }
  if (result.status === 'failed') {
    const said = await desk.said().catch(() => '');
    if (said) result.reason += `${/[.!?]$/.test(result.reason) ? '' : '.'} The window said: ${said}`;
    result.picture ??= await desk.capture(`${group}-${box}-failed`).catch(() => null);
  }
  const row = { group, box, display, cause: 'trial', picture: null, ...result };
  evidence(process.env.CVL_DESK_REPORT, row);
  recorded.add(box);
  if (row.status === 'failed') process.exitCode = 1;
}

// Do not write raw process logs, AT-SPI trees, or exceptions to the public
// artifacts. Each step reports only its explicitly selected evidence.
try {
  await desk.setup();
  if (group !== 'package' && group !== 'upgrade') await desk.launch();
  await runners[group](desk, check, setting);
} catch (error) {
  const remaining = groups[group].boxes.filter(box => !recorded.has(box));
  if (remaining.length) await check(remaining.shift(), () => { throw error; });
  for (const box of remaining) {
    await check(box, () => { throw new NotRun('An earlier prerequisite failed'); });
  }
} finally {
  if (existsSync(work)) {
    try { await desk.cleanup(); }
    catch {
      console.error('Console trial desktop cleanup did not complete.');
      process.exitCode = 1;
    } finally { rmSync(work, { recursive: true, force: true }); }
  }
}
