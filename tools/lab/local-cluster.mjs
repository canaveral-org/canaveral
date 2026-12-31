#!/usr/bin/env node
// Runs a control cluster of canaverald processes on this machine, without
// virtual machines. Every node has its own temporary directory and loopback
// ports. The nodes join, replicate and vote as installed control nodes do.
//
// The nodes take no work: containers, the mesh, KVM, systemd, power loss and
// separate clocks still need a Linux guest from tools/lab/lab.
//
// Nothing outlives this process. A watcher holds a pipe from it, so the nodes
// and their files also go when this process is killed.
import { spawn } from 'node:child_process';
import { randomBytes, randomInt, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { constants, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

const usage = `Usage: node tools/lab/local-cluster.mjs [--nodes=N] [--minutes=N] [--bin-dir=DIR] [-- COMMAND [ARG...]]

Starts N canaverald processes (1, 3 or 5; default 3) as one control cluster.
With COMMAND, runs it and stops the cluster when it ends. Without, keeps the
cluster until Ctrl-C. Either way it stops after --minutes (default 60).

Build first: cargo build --locked -p canaverald -p canaveral-cli
COMMAND gets CANAVERAL_CLUSTER, the path of a JSON file with each node's id,
API address, process id, directories and log, and the CLI with its session.`;

const root = fileURLToPath(new URL('../..', import.meta.url));
const stepLimit = 60_000;
const pause = 100;

export function parseArgs(args) {
  const options = { nodes: 3, minutes: 60, binDir: join(root, 'target/debug'), command: [] };
  const split = args.indexOf('--');
  if (split !== -1) {
    options.command = args.slice(split + 1);
    if (!options.command.length) throw new Error('A command must follow --.');
  }
  for (const arg of split === -1 ? args : args.slice(0, split)) {
    const [, name, value] = /^--(nodes|minutes|bin-dir)=(.+)$/.exec(arg) ?? [];
    if (!name) throw new Error(`Unknown argument: ${arg}`);
    if (name === 'bin-dir') options.binDir = resolve(value);
    else options[name] = /^\d{1,4}$/.test(value) ? Number(value) : NaN;
  }
  // An even number of voters tolerates no more loss than one fewer.
  if (![1, 3, 5].includes(options.nodes)) throw new Error('--nodes must be 1, 3 or 5.');
  if (!(options.minutes >= 1 && options.minutes <= 1440)) throw new Error('--minutes must be 1 to 1440.');
  return options;
}

// The watcher reads process ids until its pipe closes, which also happens when
// this process dies. It then ends the nodes and removes their directory.
const watcherScript = `
trap '' INT TERM HUP
pids=
while read -r pid; do pids="$pids $pid"; done
[ -z "$pids" ] || kill -TERM $pids 2>/dev/null
tries=0
while [ -n "$pids" ] && kill -0 $pids 2>/dev/null && [ $tries -lt 50 ]; do sleep 0.1; tries=$((tries + 1)); done
[ -z "$pids" ] || kill -KILL $pids 2>/dev/null
rm -rf -- "$1"`;

export function startWatcher(directory) {
  // Its own process group: Ctrl-C in a terminal must not end it first.
  const child = spawn('/bin/sh', ['-c', watcherScript, 'watcher', directory],
    { detached: true, stdio: ['pipe', 'ignore', 'ignore'] });
  child.stdin.on('error', () => {});
  const ended = new Promise(done => child.once('exit', done));
  let closed = false;
  return {
    // A node that starts during the stop is not on the watcher's list.
    add: pid => {
      if (closed) process.kill(pid, 'SIGKILL');
      else child.stdin.write(`${pid}\n`);
    },
    close: () => { closed = true; child.stdin.end(); return ended; },
  };
}

async function reservePorts(count) {
  const held = [];
  // Below the ephemeral ranges of Linux and macOS, so no client takes one.
  for (let attempt = 0; held.length < count && attempt < 256; attempt++) {
    const server = createServer();
    const bound = await new Promise(done => {
      server.once('error', () => done(false));
      server.listen({ port: randomInt(20_000, 30_000), host: '127.0.0.1', exclusive: true }, () => done(true));
    });
    if (bound) held.push(server);
  }
  if (held.length < count) throw new Error('Not enough free loopback ports.');
  const ports = held.map(server => server.address().port);
  await Promise.all(held.map(server => new Promise(done => server.close(done))));
  return ports;
}

async function until(what, check) {
  const end = Date.now() + stepLimit;
  let last;
  do {
    const result = await check(reason => { last = reason; });
    if (result !== undefined) return result;
    await delay(pause);
  } while (Date.now() < end);
  throw new Error(`Timed out: ${what}${last ? `. Last answer: ${last}` : ''}`);
}

// A voter that stores changes slowly for a moment is refused, not broken.
export const retryable = (status, problem) => status === 503 ||
  (status === 409 && problem?.code === 'operation_conflict');

export class Cluster {
  constructor({ binDir, directory, watcher, log }) {
    this.daemon = join(binDir, 'canaverald');
    this.client = join(binDir, 'canaveral');
    for (const file of [this.daemon, this.client]) {
      if (!existsSync(file)) throw new Error(`${file} is missing. Run: cargo build --locked -p canaverald -p canaveral-cli`);
    }
    Object.assign(this, { directory, watcher, log, nodes: [], session: join(directory, 'session.json') });
  }

  async run(program, args, cwd = this.directory) {
    const child = spawn(program, ['--output', 'json', ...args], { cwd, stdio: ['ignore', 'pipe', 'pipe'], timeout: stepLimit });
    let output = '', errors = '';
    child.stdout.on('data', data => { output += data; });
    child.stderr.on('data', data => { errors += data; });
    const status = await new Promise((done, fail) => child.once('error', fail).once('close', done));
    if (status !== 0) {
      const error = new Error(`${args[0]} failed (${status}): ${errors.trim().slice(-600)}`);
      try { error.code = JSON.parse(errors).code; } catch { /* Not a problem report. */ }
      throw error;
    }
    return output.trim() ? JSON.parse(output) : null;
  }

  cli(...args) {
    return this.run(this.client, ['--api', this.nodes[0].api, '--session-file', this.session, ...args]);
  }

  async addNode() {
    const name = `node-${this.nodes.length + 1}`;
    const directory = join(this.directory, name);
    mkdirSync(directory, { mode: 0o700 });
    const [api, raft, enrolment] = (await reservePorts(3)).map(port => `127.0.0.1:${port}`);
    const node = { name, id: null, pid: null, api: `http://${api}`, directory, log: join(directory, 'log.jsonl'),
      state: join(directory, 'state'), runtime: join(directory, 'run'), config: join(directory, 'config.json'),
      addresses: { api, raft, enrolment } };
    writeFileSync(node.config, '{}');
    return node;
  }

  // Resolves with the first line on standard output once the API listens. Only
  // a new installation prints one.
  async start(node, firstLine = false) {
    const { api, raft, enrolment } = node.addresses;
    const child = spawn(this.daemon, ['--output', 'json', 'serve', '--bind', api, '--config', node.config,
      '--state-dir', node.state, '--runtime-dir', node.runtime, '--control', 'true', '--host', 'false',
      '--replication-bind', raft, '--enrolment-bind', enrolment], { stdio: ['ignore', 'pipe', 'pipe'] });
    await new Promise((done, fail) => child.once('spawn', done).once('error', fail));
    this.watcher.add(child.pid);
    node.pid = child.pid;
    const printed = new Promise(done => createInterface({ input: child.stdout }).once('line', done));
    let last = '';
    const listening = new Promise((done, fail) => {
      createInterface({ input: child.stderr }).on('line', line => {
        // Kept in one file per node, so a command can read it while it runs.
        writeFileSync(node.log, `${line}\n`, { flag: 'a', mode: 0o600 });
        last = line;
        if (line.includes('"control role listening"')) done();
      });
      child.once('exit', (code, signal) => fail(new Error(`${node.name} ended (${signal ?? code}): ${last.slice(-600)}`)));
    });
    // A node may end later, for example when a test kills it.
    listening.catch(() => {});
    const limit = AbortSignal.timeout(stepLimit);
    const late = new Promise((_, fail) => limit.addEventListener('abort', () => fail(new Error(`${node.name} did not start: ${last.slice(-600)}`))));
    late.catch(() => {});
    await Promise.race([listening, late]);
    return firstLine ? Promise.race([printed, late]) : null;
  }

  async request(method, path, body, operation) {
    const response = await fetch(`${this.nodes[0].api}/api/v1/${path}`, {
      method, signal: AbortSignal.timeout(10_000),
      headers: { authorization: `Bearer ${this.token}`, 'content-type': 'application/json',
        ...(operation && { 'operation-id': operation }) },
      ...(body && { body: JSON.stringify(body) }),
    });
    const text = await response.text();
    let value = null;
    try { value = JSON.parse(text); } catch { /* The text goes in the error. */ }
    return { status: response.status, value, text };
  }

  controlSet() {
    return until('reading the control set', async note => {
      const { status, value, text } = await this.request('GET', 'installation/control-set');
      if (status === 200) return value;
      if (status !== 503) throw new Error(`Control set: ${status} ${text}`);
      note(text);
    });
  }

  // Prepares and applies one membership change. A voter change also wants an
  // archive of its checkpoint before it finishes.
  async change(change) {
    const operation = randomUUID();
    const path = 'installation/control-membership';
    const revision = ({ term, index, leader }) => ({ term, index, leader });
    const name = Object.keys(change)[0];
    let expectedRevision;
    await until(`preparing ${name}`, async note => {
      expectedRevision = revision((await this.controlSet()).current);
      const { status, value, text } = await this.request('PUT', path, { action: 'prepare', expectedRevision, change }, operation);
      if (status === 200) return true;
      if (!retryable(status, value)) throw new Error(`Preparing ${name}: ${status} ${text}`);
      note(text);
    });
    return until(`applying ${name}`, async note => {
      const { pending } = await this.controlSet();
      const applied = await this.request('PUT', path,
        { action: 'apply', expectedRevision: pending?.jointRevision ?? expectedRevision }, operation);
      if (applied.status === 200) return applied.value;
      note(applied.text);
      if (applied.status === 409 && applied.value?.code === 'control_checkpoint_required') {
        const position = (await this.controlSet()).pending?.checkpointRequired;
        if (position) await this.request('PUT', path, { action: 'archive', position }, operation);
        return undefined;
      }
      if (!retryable(applied.status, applied.value)) throw new Error(`Applying ${name}: ${applied.status} ${applied.text}`);
      return undefined;
    });
  }

  async bootstrap() {
    const node = await this.addNode();
    this.nodes.push(node);
    const setup = JSON.parse(await this.start(node, true)).setupCredentialFile;
    const password = join(this.directory, 'password');
    writeFileSync(password, randomBytes(24).toString('hex'), { mode: 0o600 });
    const operator = await this.cli('setup', '--credential-file', setup, '--password-file', password, '--display-name', 'Local operator');
    await this.cli('login', operator.id, '--password-file', password);
    this.token = JSON.parse(readFileSync(this.session, 'utf8')).token;
    node.id = (await this.controlSet()).current.voterSets[0][0];
    this.log(`${node.name} started the cluster at ${node.api}`);
  }

  async join() {
    const node = await this.addNode();
    const offer = join(node.directory, 'offer');
    writeFileSync(offer, (await this.cli('join-token', 'create')).joinString, { mode: 0o600 });
    node.id = (await this.run(this.daemon, ['join', '--state-dir', node.state, '--offer-file', offer])).nodeId;
    const roles = join(node.directory, 'roles.json');
    writeFileSync(roles, JSON.stringify({ control: true, host: [] }));
    await until(`giving ${node.name} the control role`, async note => {
      const { version } = await this.cli('node', 'show', node.id);
      try {
        await this.cli('node', 'update', node.id, '--version', String(version), '--roles-file', roles);
        return true;
      } catch (error) {
        if (error.code !== 'version_conflict') throw error;
        note(error.message);
        return undefined;
      }
    });
    const request = await this.run(this.daemon, ['control-request', '--state-dir', node.state,
      '--replication-address', node.addresses.raft]);
    await this.change(request);
    writeFileSync(node.config, JSON.stringify({ installed_join: true, control: true, host: false,
      replication_bind: node.addresses.raft }));
    await this.run(this.daemon, ['serve', '--system', '--config', node.config, '--state-dir', node.state,
      '--runtime-dir', node.runtime, '--stage-join']);
    await this.start(node);
    await this.change({ UpdateEndpoints: {
      identity: request.AddLearner.peer.identity,
      endpoints: { replication: [node.addresses.raft], enrolment: [node.addresses.enrolment], api: node.addresses.api },
      leaf_spki: null,
    } });
    this.nodes.push(node);
    this.log(`${node.name} joined at ${node.api}`);
  }

  async form(count) {
    await this.bootstrap();
    if (count === 1) return;
    const [first] = this.nodes;
    const { installationId } = await this.cli('join-token', 'material');
    await this.change({ UpdateEndpoints: {
      identity: { installation_id: installationId, node_id: first.id, incarnation: 1, epoch: 1 },
      endpoints: { replication: [first.addresses.raft], enrolment: [first.addresses.enrolment], api: first.addresses.api },
      leaf_spki: null,
    } });
    while (this.nodes.length < count) await this.join();
    const voters = this.nodes.map(node => node.id);
    await this.change({ Transition: { voters, departing: {} } });
    const { voterSets } = (await this.controlSet()).current;
    if (voterSets.length !== 1 || voterSets[0].length !== count || !voters.every(id => voterSets[0].includes(id))) {
      throw new Error(`Expected ${count} voters, got ${JSON.stringify(voterSets)}`);
    }
    this.log(`All ${count} nodes vote`);
  }

  describe() {
    const { nodes, client, session } = this;
    return { cli: client, session, nodes: nodes.map(({ name, id, api, pid, state, runtime, log }) => ({ name, id, api, pid, state, runtime, log })) };
  }
}

export async function main(args, log = line => process.stderr.write(`${line}\n`)) {
  if (args.includes('--help') && !args.slice(0, args.indexOf('--help')).includes('--')) {
    log(usage);
    return 0;
  }
  let options;
  try { options = parseArgs(args); } catch (error) {
    log(`${error.message}\n\n${usage}`);
    return 2;
  }
  const directory = realpathSync(mkdtempSync(join(tmpdir(), 'cvl-local-')));
  const watcher = startWatcher(directory);
  let child, stop;
  const stopped = new Promise(done => { stop = done; });
  const signals = ['SIGINT', 'SIGTERM', 'SIGHUP'];
  const onSignal = signal => stop(128 + constants.signals[signal]);
  for (const signal of signals) process.on(signal, onSignal);
  const timer = setTimeout(() => { log(`Stopping after ${options.minutes} minutes`); stop(124); }, options.minutes * 60_000);
  const work = async () => {
    const cluster = new Cluster({ binDir: options.binDir, directory, watcher, log });
    await cluster.form(options.nodes);
    const file = join(directory, 'cluster.json');
    writeFileSync(file, JSON.stringify(cluster.describe(), null, 2), { mode: 0o600 });
    if (!options.command.length) {
      log(`Ready: ${file}\n${cluster.client} --api ${cluster.nodes[0].api} --session-file ${cluster.session} node list\nCtrl-C stops it.`);
      return new Promise(() => {});
    }
    const [program, ...rest] = options.command;
    child = spawn(program, rest, { stdio: 'inherit', env: { ...process.env, CANAVERAL_CLUSTER: file } });
    return new Promise((done, fail) => child.once('error', fail)
      .once('exit', (code, signal) => done(code ?? 128 + constants.signals[signal])));
  };
  try {
    return await Promise.race([work(), stopped]);
  } catch (error) {
    log(`Failed: ${error.message}`);
    return 1;
  } finally {
    clearTimeout(timer);
    child?.kill('SIGTERM');
    await watcher.close();
    for (const signal of signals) process.off(signal, onSignal);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(await main(process.argv.slice(2)));
}
