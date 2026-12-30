import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { command, ConsoleError, TrialError, until } from './desktop.mjs';
import { chooseResult } from './steps.mjs';

export const ENTRY = '/usr/share/applications/com.canaveral.console.desktop';
export const PROFILE_TITLE = 'Trial Cluster';
export const OWNER = 'Trial Operator';
export const MEMBER = 'Trial Member';
export const stateDirectory = desk => join(desk.home, '.local/state/canaveral-core');

export function credentials(index = 0) {
  const node = process.env.CVL_NODES?.split(' ')[index]?.split('.').at(-1);
  if (!node) throw new TrialError('The installed cluster fixture did not provide its node');
  const root = join(process.env.CVL_TEST_TMP, `control-${node}`);
  const read = name => readFileSync(join(root, name), 'utf8').trim();
  return { root, read };
}

export function cli(desk, ...args) {
  const text = command(process.env.CVL_CLI, ['--output', 'json', ...args], { env: desk.env });
  try { return text ? JSON.parse(text) : null; }
  catch { throw new TrialError('The CLI did not return valid JSON'); }
}

export function requireConsole(value, reason) {
  if (!value) throw new ConsoleError(reason);
}

export async function go(desk, name, query = name) {
  await desk.key('ctrl+k');
  await desk.waitFor('Find or do', /entry/);
  await desk.fill('Find or do', query);
  await chooseResult(desk, name);
  await desk.key('Return');
  await until('Find or do did not close after choosing a result', async () =>
    !(await desk.nodes()).some(node => node.name === 'Find or do' && node.role === 'entry'));
}

export async function connect(desk, cluster, { title = PROFILE_TITLE, alreadyOpen = false } = {}) {
  if (!alreadyOpen) {
    if (desk.display === 'x11') await desk.click('Connect to a cluster');
    else await desk.press('Connect to a cluster');
  }
  await enterLink(desk, cluster.read('link'));
  await desk.waitFor(linkForm.name, /entry/);
  await desk.fill(linkForm.name, title);
  await desk.press(linkForm.save);
  await desk.waitFor(linkForm.account, /entry/);
}

const linkForm = { link: 'Connection link', next: 'Continue', name: 'Your name for it', save: 'Save and sign in', account: 'Account ID' };

export async function enterLink(desk, link) {
  await desk.fill(linkForm.link, link, { secret: true });
  await desk.press(linkForm.next);
}

export async function signIn(desk, id, password, name) {
  await desk.fill('Account ID', id);
  await desk.fill('Password', password, { secret: true });
  await desk.press('Sign in');
  await until('The Console did not sign in to the expected account', () => desk.has(new RegExp(name)));
}

async function signOut(desk) {
  await go(desk, 'Connection');
  await desk.press('Sign out');
  await desk.waitFor('Account ID', /entry/);
}

export function sharedSession(desk) {
  const directory = join(stateDirectory(desk), 'profiles');
  const profiles = readdirSync(directory, { withFileTypes: true })
    .filter(entry => entry.isDirectory());
  if (profiles.length !== 1) throw new TrialError('Expected one Console profile in the fresh home');
  const session = join(directory, profiles[0].name, 'session.json');
  requireConsole((statSync(session).mode & 0o077) === 0, 'The saved sign-in is readable by other users');
  return profiles[0].name;
}

export async function accounts(desk, check) {
  const cluster = credentials();
  const passwordFile = name => ({ value: cluster.read(name), path: join(cluster.root, name) });
  const first = passwordFile('first-password');
  let id;
  let profile;

  await check('296-1', async () => {
    await connect(desk, cluster);
    await desk.press('Set up an account');
    await desk.fill('Setup credential', cluster.read('new-account'), { secret: true });
    await desk.fill('Your name', MEMBER);
    await desk.fill('New password', first.value, { secret: true });
    await desk.fill('New password again', first.value, { secret: true });
    await desk.press('Set up account');
    const said = await desk.waitFor(/Your account ID is [a-f0-9-]{36}/i);
    id = said.name.match(/[a-f0-9-]{36}/i)?.[0];
    requireConsole(id, 'The setup notice did not provide the new account ID');

    await go(desk, 'Account');
    await desk.press('Accept an invitation');
    await desk.fill('Setup credential', cluster.read('invite'), { secret: true });
    await desk.press('Accept');
    await desk.waitFor('Trial Invitation, Member');

    await signOut(desk);
    await signIn(desk, id, first.value, MEMBER);
    profile = sharedSession(desk);
    const me = cli(desk, '--profile', profile, 'whoami');
    requireConsole(me?.account?.id === id && me.memberships.some(row => row.organisationId === cluster.read('other-org')),
      'The CLI did not confirm the same account and accepted organisation invitation');

    await desk.close();
    await desk.launch();
    await go(desk, 'Account');
    await desk.waitFor('Trial Invitation, Member');
    return {
      status: 'passed',
      reason: 'Opened the TLS link, set up an account, accepted the invitation, signed out and back in. Switching is graded by clusters.',
      picture: await desk.capture('accounts', 'Trial Invitation, Member'),
    };
  });

  await check('304-9', async () => {
    if (!profile || !id) return { status: 'not run', reason: 'The account setup and sign-in prerequisite did not finish' };
    const next = passwordFile('new-password');
    await go(desk, 'Account');
    await desk.waitFor('Change name', /button/);
    const hasPasswordAction = await desk.has(/^Change (?:your )?password$/i);
    if (hasPasswordAction) {
      await desk.press(/^Change (?:your )?password$/i);
      await desk.fill('Current password', first.value, { secret: true });
      await desk.fill('New password', next.value, { secret: true });
      if (await desk.has('New password again')) await desk.fill('New password again', next.value, { secret: true });
      await desk.press(/^(?:Change password|Save)$/);
      await desk.waitFor('Change name', /button/);
    } else {
      cli(desk, '--profile', profile, 'account', 'change-password',
        '--current-password-file', first.path, '--new-password-file', next.path);
    }
    await signOut(desk);
    cli(desk, '--profile', profile, 'login', id, '--password-file', next.path);
    await until('The Console did not notice the CLI sign-in', () => desk.has(new RegExp(MEMBER)));
    await signOut(desk);
    await signIn(desk, id, next.value, MEMBER);
    requireConsole(cli(desk, '--profile', profile, 'whoami')?.account?.id === id,
      'The CLI did not read the Console sign-in with the new password');
    return {
      status: 'passed',
      reason: hasPasswordAction ? 'Changed the password in the Console. Console and CLI both reused the other program’s sign-in.'
        : 'Console and CLI reused the other program’s sign-in. Password changed through the CLI because the Console offers no password action.',
    };
  });
}
