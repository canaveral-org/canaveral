import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { canCapture, sayNames, sayOpen } from './privacy.mjs';
import { groups, looksThemes, matrix, table } from './results.mjs';
import { chooseResult, command, ConsoleError, contrastRatio, exact, expiredLink, horizontalOverflow, isResult, openServiceTab, operationIds, tabTo, TrialError, typeVerified } from './steps.mjs';
import { routeVariants, screens, serviceTabs, unexpectedActions } from './screens-inventory.mjs';
import { outageObservation } from './trouble-inventory.mjs';

const result = (display, status, extra = {}) => ({
  group: 'screens', box: '296-2', display, status, cause: 'console',
  reason: 'Observation', picture: null, ...extra,
});

test('Console trial schedules only the groups that are written with its guest and display needs', () => {
  assert.deepEqual(matrix('all'), [
    { group: 'accounts', display: 'x11', controls: 1, hosts: 0, ready: true },
    { group: 'screens', display: 'x11', controls: 1, hosts: 0, ready: true },
    { group: 'screens', display: 'wayland', controls: 1, hosts: 0, ready: true },
    { group: 'package', display: 'x11', controls: 0, hosts: 0, ready: true },
    { group: 'package', display: 'wayland', controls: 0, hosts: 0, ready: true },
    { group: 'upgrade', display: 'x11', controls: 1, hosts: 0, ready: true },
    { group: 'clusters', display: 'x11', controls: 2, hosts: 0, ready: true },
    { group: 'trouble', display: 'x11', controls: 1, hosts: 0, ready: true },
    ...looksThemes.map(theme => ({ group: 'looks', display: `x11-${theme}`, controls: 1, hosts: 0, ready: true })),
    { group: 'services', display: 'x11', controls: 1, hosts: 1, ready: true },
  ]);
  assert.equal(matrix('clusters')[0].controls, 2);
  assert.equal(matrix('services')[0].hosts, 1);
  assert.equal(matrix('looks')[0].ready, true);
  assert.deepEqual(matrix('screens,upgrade').map(entry => entry.group), ['screens', 'screens', 'upgrade']);
  assert.throws(() => matrix('constructor'), /Unknown Console trial group/);
  const all = table('all', [], 'success').text;
  assert.equal(all.split('\n').filter(line => /\| not run \|/.test(line)).length,
    Object.values(groups).reduce((sum, group) => sum + group.boxes.length, 0));
  assert.match(all, /pending the second hand-over/);
  const start = readFileSync(new URL('./hosted.sh', import.meta.url), 'utf8');
  const started = [...start.matchAll(/^  ([a-z|]+)\)$/gm)].flatMap(match => match[1].split('|'));
  assert.deepEqual([...new Set(matrix('all').map(one => one.group))].filter(group => !started.includes(group)), []);
});

test('Console visual probes use WCAG luminance and recognize horizontal overflow', () => {
  assert.equal(contrastRatio('ffffff', '000000'), 21);
  assert.equal(contrastRatio('123456', '123456'), 1);
  assert.ok(contrastRatio('ffffff', '777777') < 4.5);
  assert.equal(horizontalOverflow([400, 40, 350, 30], 720), true);
  assert.equal(horizontalOverflow([400, 40, 320, 30], 720), false);
  assert.equal(horizontalOverflow([-2147483648, -2147483648, 320, 30], 720), false);
});

test('Console outage grades cached data only when its own screen marks its age', () => {
  const cached = ['Open project Trial Project'];
  assert.equal(outageObservation('Projects', cached, cached), 'unmarked');
  assert.equal(outageObservation('Projects', cached, [...cached, 'The Console could not reach the installation.']), 'unmarked');
  assert.equal(outageObservation('Projects', cached, [
    ...cached, 'The Console could not reach the installation.', 'Last read at 08:15.',
  ]), 'aged');
  assert.equal(outageObservation('Projects', cached, ['The Console could not reach the installation.']), 'cleared');
  assert.equal(outageObservation('Project', cached, ['Loading…']), 'unverified');
  assert.equal(outageObservation('Appearance', [], ['Dark']), 'local');
});

test('Console cluster trial keeps the link shape and compares operations by ID', () => {
  assert.equal(expiredLink('example?until=3456&name=before'), 'example?until=1&name=before');
  assert.equal(expiredLink('example?name=after&until=6543'), 'example?name=after&until=1');
  assert.throws(() => expiredLink('example?name=no-date'), /validity date/);
  assert.deepEqual([...operationIds({ paths: {
    '/one': { get: { operationId: 'readOne' }, parameters: [] },
    '/two': { delete: { operationId: 'deleteTwo' } },
  } })], ['readOne', 'deleteTwo']);
  assert.equal(exact('a.b').test('axb'), false);
});

test('Console typing retries a wrong character without exposing either value', async () => {
  const typed = [];
  await typeVerified({
    name: 'Connection link', text: 'a?B', masked: false, paces: [10, 25],
    type: async pace => { typed.push(pace); },
    read: async () => typed.length === 1 ? 'a/B' : 'a?B',
  });
  assert.deepEqual(typed, [10, 25]);
  await assert.rejects(typeVerified({
    name: 'Connection link', text: 'private fixture', masked: false, paces: [],
    type: async () => {}, read: async () => null,
  }), { message: 'Keyboard input in “Connection link” could not be verified' });
});

test('Console trial requires both display results and names Console and trial failures', () => {
  const x11 = result('x11', 'passed', { picture: 'opened.png' });
  assert.match(table('screens', [x11], 'success').text,
    /\| screens \| 296-2 \| not run \| x11 passed.*wayland not run.*x11\/opened.png/);
  assert.match(table('screens', [x11, result('wayland', 'passed')], 'success').text,
    /\| screens \| 296-2 \| passed \|/);
  const failed = table('screens', [
    result('x11', 'failed'), result('wayland', 'failed', { cause: 'trial' }),
  ], 'success');
  assert.equal(failed.failed, true);
  assert.match(failed.text, /x11 failed\. console failure.*wayland failed\. trial failure/);
  assert.match(table('screens', [x11, x11], 'success').text, /invalid or duplicate trial evidence/);
  assert.match(table('accounts', [], 'failure').text, /shared build did not finish/);
});

test('Console trial report redacts diagnostics and refuses unsafe picture names', () => {
  const rows = [
    result('x11', 'passed', { reason: 'password=public-test-marker' }),
    result('wayland', 'passed', { picture: '../outside.png' }),
  ];
  const { text } = table('screens', rows, 'success');
  assert.doesNotMatch(text, /public-test-marker|outside\.png/);
  assert.match(text, /sensitive line omitted/);
  assert.match(text, /invalid or duplicate trial evidence/);
});

test('Console trial refuses screenshots of secret surfaces or after entering secrets', () => {
  const node = (name, role = 'label', kids = []) => ({ name, role, kids });
  const clean = node('Account', 'panel', [node('Trial Member')]);
  const options = { exposed: false, expected: 'Trial Member', secrets: ['secret-fixture'] };
  assert.equal(canCapture(clean, options), true);
  assert.equal(canCapture(clean, { ...options, expected: 'Another screen' }), false);
  assert.equal(canCapture(clean, { ...options, exposed: true }), false);
  // A failed step names nothing the picture must show, and keeps every other rule.
  const failure = { ...options, expected: undefined };
  assert.equal(canCapture(clean, failure), true);
  assert.equal(canCapture(clean, { ...failure, exposed: true }), false);
  for (const blocked of [
    node('Password', 'password entry'), node('Recovery', 'dialog'), node('Copy key', 'alert'),
    node('I have saved it'), node('canaveral://connect/fixture'), node('cnv_abcdefghijklmnopqr'),
    node('The value is secret-fixture'), node('this-is-a-console-join-string-which-is-far-too-long-to-be-a-label-12345'),
  ]) {
    assert.equal(canCapture(node('Account', 'panel', [...clean.kids, blocked]), options), false);
    assert.equal(canCapture(node('Account', 'panel', [...clean.kids, blocked]), failure), false);
  }
  assert.equal(canCapture(null, options), false);
});

test('Console screen inventory covers every route and rejects unknown visible actions', () => {
  const model = readFileSync(new URL('../../../../src/apps/console/src/model/route.rs', import.meta.url), 'utf8');
  assert.deepEqual(Object.keys(screens).sort(), routeVariants(model).sort());
  assert.deepEqual(serviceTabs, ['Deployments', 'Variables', 'Metrics', 'Logs', 'Settings']);
  const unexpected = { name: 'Surprise action', role: 'button' };
  assert.deepEqual(unexpectedActions([
    { name: 'Rename', role: 'button' }, { name: 'Installation ID', role: 'label' }, unexpected,
  ], 'Installation'), [unexpected]);
});

test('Console trial names an unknown action and nothing that may be a secret', () => {
  const named = name => ({ name });
  assert.equal(sayNames([named('Open the map'), named('Open the map'), named('Copy secret-fixture')], ['secret-fixture']),
    '“Open the map”, one that is not printed');
  assert.equal(sayNames([named('canaveral://connect/fixture')]), 'one that is not printed');
  assert.equal(sayNames([named('word '.repeat(20).trim())]).length, 62);

  const node = (name, role, kids = []) => ({ name, role, kids });
  const window = node('Console', 'window', [node('Outside', 'label'), node('New volume', 'dialog', [
    node('No room is left.', 'alert'), node('Make', 'button'), node('Size', 'text entry'), node('It is secret-fixture', 'label'),
  ])]);
  assert.equal(sayOpen(window, { secrets: ['secret-fixture'] }), '“New volume”, “No room is left.”, one that is not printed');
  assert.equal(sayOpen(window, { exposed: true }), '');
});

// A window that moves the focus some reads after the key was pressed.
function slowWindow(controls, { reads = 3, selected } = {}) {
  let at = 0;
  let next = 0;
  let wait = 0;
  return {
    focus(name) { return tabTo(this, name, node => node.name === name); },
    nodes: async () => {
      if (wait && --wait === 0) at = next;
      return controls.map(([name, role], index) => ({
        name, role, enabled: true, focused: index === at, selected: name === selected, address: ['app', name], kids: [],
      }));
    },
    key: async key => {
      if (key === 'Return') selected = controls[at][0];
      else [next, wait] = [(at + 1) % controls.length, reads];
    },
  };
}

test('Console trial waits for a slow window before it says that the keyboard cannot go on', async () => {
  const desk = slowWindow([['Connection link', 'entry'], ['Continue', 'button'], ['Back', 'button']]);
  assert.equal((await desk.focus('Continue')).name, 'Continue');
  await assert.rejects(desk.focus('Unreachable'), error =>
    error instanceof ConsoleError && /could not be reached with Tab/.test(error.message));
});

test('Console trial goes round again for a button that is switched on late', async () => {
  const controls = [['Connection link', 'entry'], ['Back', 'button']];
  const desk = slowWindow(controls);
  const { key } = desk;
  let presses = 0;
  desk.key = async name => {
    if (++presses === 2) controls.push(['Continue', 'button']);
    await key(name);
  };
  assert.equal((await desk.focus('Continue')).name, 'Continue');
});

test('Console trial opens a service tab from the one that is shown', async () => {
  const desk = slowWindow(serviceTabs.map(tab => [tab, 'page tab']), { selected: 'Logs' });
  await openServiceTab(desk, 'Variables');
  assert.equal((await desk.nodes()).find(node => node.selected).name, 'Variables');
});

test('Console trial goes to the result that is wanted, not to one that starts the same', async () => {
  assert.ok(isResult('Projects, Action', 'Projects'));
  assert.ok(isResult('Trial Project, Project', 'Trial Project'));
  assert.ok(isResult('web, Trial Project, Service', 'web, Trial Project'));
  assert.ok(!isResult('web, Trial Project, Service', 'web'));
  assert.ok(!isResult('Trial Project two, Project', 'Trial Project'));
  const names = ['Account, Trial Project, Service', 'Account, Action', 'Account settings, Action'];
  let at = 0;
  const desk = {
    nodes: async () => [{ name: 'Find or do', role: 'list box', kids: names.map((name, index) => (
      { name, role: 'list item', selected: index === at, kids: [] })) }],
    key: async () => { at = (at + 1) % names.length; },
  };
  await chooseResult(desk, 'Account');
  assert.equal(names[at], 'Account, Action');
});

test('Console trial runs a program without output and never repeats what it wrote', () => {
  const node = process.execPath;
  assert.equal(command(node, ['-e', 'process.stdin.resume()'], { input: 'text', stdio: ['pipe', 'ignore', 'pipe'] }), '');
  assert.equal(command(node, ['-e', 'console.log(" said ")']), 'said');
  const fails = script => {
    try { command(node, ['-e', script, 'private-argument']); } catch (error) { return error; }
  };
  const refused = fails('console.error(JSON.stringify({ apiCode: "volume_unavailable", detail: "private" })); process.exit(3)');
  assert.ok(refused instanceof TrialError);
  assert.match(refused.message, /\(volume_unavailable\)$/);
  assert.match(fails('process.exit(3)').message, /\(exit 3\)$/);
  assert.doesNotMatch(refused.message, /private/);
});
