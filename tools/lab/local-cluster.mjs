#!/usr/bin/env node
// Runs a control cluster of canaverald processes on this machine, without
// virtual machines. Every node has its own temporary directory and loopback
// ports. The nodes join, replicate and vote as installed control nodes do.
//
// The nodes take no work: containers, the mesh, KVM, systemd, power loss and
// separate clocks still need a Linux guest from tools/lab/lab.
//
// Nothing outlives this process. A supervisor in a session of its own makes the
// directory and starts every program, the command too. It ends them and removes
// the directory once its channel to this process closes, also when this is killed.
import { fork, spawn } from 'node:child_process';
import { randomBytes, randomInt, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { connect, createServer } from 'node:net';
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
COMMAND has no standard input, and is killed when the cluster stops first. It
gets CANAVERAL_CLUSTER, the path of a JSON file with each node's id, API address,
process id, configuration, directories and log, and the paths of the daemon and
of the CLI with its session. Import killNode from this file to crash a node: it
never signals another process that got the same id.`;

const root = fileURLToPath(new URL('../..', import.meta.url));
const stepLimit = 60_000;
const pause = 100;

export function parseArgs(args) {
  const options = { nodes: 3, minutes: 60, binDir: join(root, 'target/debug'), command: [] };
  const split = args.indexOf('--');
  if (split !== -1) {
    options.command = args.slice(split + 1);
    if (!options.command[0]) {
      throw new Error('A command must follow --.');
    }
  }
  for (const arg of split === -1 ? args : args.slice(0, split)) {
    const [, name, value] = /^--(nodes|minutes|bin-dir)=(.+)$/.exec(arg) ?? [];
    if (!name) {
      throw new Error(`Unknown argument: ${arg}`);
    }
    if (name === 'bin-dir') {
      options.binDir = resolve(value);
    } else {
      options[name] = /^\d{1,4}$/.test(value) ? Number(value) : Number.NaN;
    }
  }
  // An even number of voters tolerates no more loss than one fewer.
  if (![1, 3, 5].includes(options.nodes)) {
    throw new Error('--nodes must be 1, 3 or 5.');
  }
  if (!(options.minutes >= 1 && options.minutes <= 1440)) {
    throw new Error('--minutes must be 1 to 1440.');
  }
  return options;
}

// The programs that the supervisor started and has not seen end. It signals
// only these, never a stored process id: another program can have that by now.
export class Children {
  #running = new Map();
  #closed = false;

  async spawn(program, args, options) {
    if (this.#closed) {
      throw new Error('The cluster is stopping.');
    }
    const child = spawn(program, args, options);
    child.leadsGroup = Boolean(options.detached);
    this.#running.set(
      child,
      new Promise((done) => {
        const ended = () => {
          this.#running.delete(child);
          done();
        };
        child.once('exit', ended).once('error', () => {
          if (child.pid === undefined) {
            ended();
          }
        });
      }),
    );
    await new Promise((done, fail) => child.once('spawn', done).once('error', fail));
    return child;
  }

  // A detached child leads a process group, which its own children are in. The
  // group keeps its id for as long as the child has not been seen to end. So it
  // is killed at once: after a softer signal the child could end before the rest.
  #signal(signal) {
    for (const child of this.#running.keys()) {
      if (!child.leadsGroup) {
        child.kill(signal);
      } else {
        try {
          process.kill(-child.pid, 'SIGKILL');
        } catch {
          /* It is ending. */
        }
      }
    }
  }

  // Resolves once the child has ended. Refuses one that ended before.
  async kill(child) {
    const ended = this.#running.get(child);
    if (!ended) {
      throw new Error('It had already ended.');
    }
    child.kill('SIGKILL');
    await ended;
  }

  async stop() {
    this.#closed = true;
    const ended = Promise.all(this.#running.values());
    this.#signal('SIGTERM');
    await Promise.race([ended, delay(5000)]);
    this.#signal('SIGKILL');
    await ended;
  }
}

async function reservePorts(count) {
  const held = [];
  // Below the ephemeral ranges of Linux and macOS, so no client takes one.
  for (let attempt = 0; held.length < count && attempt < 256; attempt++) {
    const server = createServer();
    const bound = await new Promise((done) => {
      server.once('error', () => done(false));
      server.listen({ port: randomInt(20_000, 30_000), host: '127.0.0.1', exclusive: true }, () =>
        done(true),
      );
    });
    if (bound) {
      held.push(server);
    }
  }
  if (held.length < count) {
    throw new Error('Not enough free loopback ports.');
  }
  const ports = held.map((server) => server.address().port);
  await Promise.all(held.map((server) => new Promise((done) => server.close(done))));
  return ports;
}

async function until(what, check) {
  const end = Date.now() + stepLimit;
  let last;
  do {
    const result = await check((reason) => {
      last = reason;
    });
    if (result !== undefined) {
      return result;
    }
    await delay(pause);
  } while (Date.now() < end);
  throw new Error(`Timed out: ${what}${last ? `. Last answer: ${last}` : ''}`);
}

// A voter that stores changes slowly for a moment is refused, not broken.
export const retryable = (status, problem) =>
  status === 503 || (status === 409 && problem?.code === 'operation_conflict');

export class Cluster {
  constructor({ binDir, directory, children, log }) {
    this.daemon = join(binDir, 'canaverald');
    this.client = join(binDir, 'canaveral');
    for (const file of [this.daemon, this.client]) {
      if (!existsSync(file)) {
        throw new Error(
          `${file} is missing. Run: cargo build --locked -p canaverald -p canaveral-cli`,
        );
      }
    }
    Object.assign(this, {
      directory,
      children,
      log,
      nodes: [],
      session: join(directory, 'session.json'),
    });
  }

  async run(program, args, cwd = this.directory) {
    const child = await this.children.spawn(program, ['--output', 'json', ...args], {
      cwd,
      stdio: ['ignore', 'pipe', 'pipe'],
      timeout: stepLimit,
    });
    let output = '';
    let errors = '';
    child.stdout.on('data', (data) => {
      output += data;
    });
    child.stderr.on('data', (data) => {
      errors += data;
    });
    const status = await new Promise((done) => child.once('close', done));
    if (status !== 0) {
      const error = new Error(`${args[0]} failed (${status}): ${errors.trim().slice(-600)}`);
      try {
        error.code = JSON.parse(errors).code;
      } catch {
        /* Not a problem report. */
      }
      throw error;
    }
    return output.trim() ? JSON.parse(output) : null;
  }

  cli(...args) {
    return this.run(this.client, [
      '--api',
      this.nodes[0].api,
      '--session-file',
      this.session,
      ...args,
    ]);
  }

  async addNode() {
    const name = `node-${this.nodes.length + 1}`;
    const directory = join(this.directory, name);
    mkdirSync(directory, { mode: 0o700 });
    const [api, raft, enrolment] = (await reservePorts(3)).map((port) => `127.0.0.1:${port}`);
    const node = {
      name,
      id: null,
      pid: null,
      api: `http://${api}`,
      directory,
      log: join(directory, 'log.jsonl'),
      state: join(directory, 'state'),
      runtime: join(directory, 'run'),
      config: join(directory, 'config.json'),
      addresses: { api, raft, enrolment },
    };
    writeFileSync(node.config, '{}');
    return node;
  }

  // Resolves with the first line on standard output once the API listens. Only
  // a new installation prints one.
  async start(node, firstLine = false) {
    const { api, raft, enrolment } = node.addresses;
    const child = await this.children.spawn(
      this.daemon,
      [
        '--output',
        'json',
        'serve',
        '--bind',
        api,
        '--config',
        node.config,
        '--state-dir',
        node.state,
        '--runtime-dir',
        node.runtime,
        '--control',
        'true',
        '--host',
        'false',
        '--replication-bind',
        raft,
        '--enrolment-bind',
        enrolment,
      ],
      { stdio: ['ignore', 'pipe', 'pipe'] },
    );
    node.child = child;
    node.pid = child.pid;
    const printed = new Promise((done) =>
      createInterface({ input: child.stdout }).once('line', done),
    );
    let last = '';
    const listening = new Promise((done, fail) => {
      createInterface({ input: child.stderr }).on('line', (line) => {
        // Kept in one file per node, so a command can read it while it runs.
        writeFileSync(node.log, `${line}\n`, { flag: 'a', mode: 0o600 });
        last = line;
        if (line.includes('"control role listening"')) {
          done();
        }
      });
      child.once('exit', (code, signal) =>
        fail(new Error(`${node.name} ended (${signal ?? code}): ${last.slice(-600)}`)),
      );
    });
    // A node may end later, for example when a test kills it.
    listening.catch(() => {});
    const limit = AbortSignal.timeout(stepLimit);
    const late = new Promise((_, fail) =>
      limit.addEventListener('abort', () =>
        fail(new Error(`${node.name} did not start: ${last.slice(-600)}`)),
      ),
    );
    late.catch(() => {});
    await Promise.race([listening, late]);
    return firstLine ? Promise.race([printed, late]) : null;
  }

  async request(method, path, body, operation) {
    const response = await fetch(`${this.nodes[0].api}/api/v1/${path}`, {
      method,
      signal: AbortSignal.timeout(10_000),
      headers: {
        authorization: `Bearer ${this.token}`,
        'content-type': 'application/json',
        ...(operation && { 'operation-id': operation }),
      },
      ...(body && { body: JSON.stringify(body) }),
    });
    const text = await response.text();
    let value = null;
    try {
      value = JSON.parse(text);
    } catch {
      /* The text goes in the error. */
    }
    return { status: response.status, value, text };
  }

  controlSet() {
    return until('reading the control set', async (note) => {
      const { status, value, text } = await this.request('GET', 'installation/control-set');
      if (status === 200) {
        return value;
      }
      if (status !== 503) {
        throw new Error(`Control set: ${status} ${text}`);
      }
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
    await until(`preparing ${name}`, async (note) => {
      expectedRevision = revision((await this.controlSet()).current);
      const { status, value, text } = await this.request(
        'PUT',
        path,
        { action: 'prepare', expectedRevision, change },
        operation,
      );
      if (status === 200) {
        return true;
      }
      if (!retryable(status, value)) {
        throw new Error(`Preparing ${name}: ${status} ${text}`);
      }
      note(text);
    });
    return until(`applying ${name}`, async (note) => {
      const { pending } = await this.controlSet();
      const applied = await this.request(
        'PUT',
        path,
        { action: 'apply', expectedRevision: pending?.jointRevision ?? expectedRevision },
        operation,
      );
      if (applied.status === 200) {
        return applied.value;
      }
      note(applied.text);
      if (applied.status === 409 && applied.value?.code === 'control_checkpoint_required') {
        const position = (await this.controlSet()).pending?.checkpointRequired;
        if (position) {
          await this.request('PUT', path, { action: 'archive', position }, operation);
        }
        return;
      }
      if (!retryable(applied.status, applied.value)) {
        throw new Error(`Applying ${name}: ${applied.status} ${applied.text}`);
      }
    });
  }

  async bootstrap() {
    const node = await this.addNode();
    this.nodes.push(node);
    const setup = JSON.parse(await this.start(node, true)).setupCredentialFile;
    const password = join(this.directory, 'password');
    writeFileSync(password, randomBytes(24).toString('hex'), { mode: 0o600 });
    const operator = await this.cli(
      'setup',
      '--credential-file',
      setup,
      '--password-file',
      password,
      '--display-name',
      'Local operator',
    );
    await this.cli('login', operator.id, '--password-file', password);
    this.token = JSON.parse(readFileSync(this.session, 'utf8')).token;
    node.id = (await this.controlSet()).current.voterSets[0][0];
    this.log(`${node.name} started the cluster at ${node.api}`);
  }

  async join() {
    const node = await this.addNode();
    const offer = join(node.directory, 'offer');
    writeFileSync(offer, (await this.cli('join-token', 'create')).joinString, { mode: 0o600 });
    node.id = (
      await this.run(this.daemon, ['join', '--state-dir', node.state, '--offer-file', offer])
    ).nodeId;
    const roles = join(node.directory, 'roles.json');
    writeFileSync(roles, JSON.stringify({ control: true, host: [] }));
    await until(`giving ${node.name} the control role`, async (note) => {
      const { version } = await this.cli('node', 'show', node.id);
      try {
        await this.cli(
          'node',
          'update',
          node.id,
          '--version',
          String(version),
          '--roles-file',
          roles,
        );
        return true;
      } catch (error) {
        if (error.code !== 'version_conflict') {
          throw error;
        }
        note(error.message);
      }
    });
    const request = await this.run(this.daemon, [
      'control-request',
      '--state-dir',
      node.state,
      '--replication-address',
      node.addresses.raft,
    ]);
    await this.change(request);
    writeFileSync(
      node.config,
      JSON.stringify({
        installed_join: true,
        control: true,
        host: false,
        replication_bind: node.addresses.raft,
      }),
    );
    await this.run(this.daemon, [
      'serve',
      '--system',
      '--config',
      node.config,
      '--state-dir',
      node.state,
      '--runtime-dir',
      node.runtime,
      '--stage-join',
    ]);
    await this.start(node);
    await this.change({
      UpdateEndpoints: {
        identity: request.AddLearner.peer.identity,
        endpoints: {
          replication: [node.addresses.raft],
          enrolment: [node.addresses.enrolment],
          api: node.addresses.api,
        },
        leaf_spki: null,
      },
    });
    this.nodes.push(node);
    this.log(`${node.name} joined at ${node.api}`);
  }

  async form(count) {
    await this.bootstrap();
    if (count === 1) {
      return;
    }
    const [first] = this.nodes;
    const { installationId } = await this.cli('join-token', 'material');
    await this.change({
      UpdateEndpoints: {
        identity: { installation_id: installationId, node_id: first.id, incarnation: 1, epoch: 1 },
        endpoints: {
          replication: [first.addresses.raft],
          enrolment: [first.addresses.enrolment],
          api: first.addresses.api,
        },
        leaf_spki: null,
      },
    });
    while (this.nodes.length < count) {
      await this.join();
    }
    const voters = this.nodes.map((node) => node.id);
    await this.change({ Transition: { voters, departing: {} } });
    const { voterSets } = (await this.controlSet()).current;
    if (
      voterSets.length !== 1 ||
      voterSets[0].length !== count ||
      !voters.every((id) => voterSets[0].includes(id))
    ) {
      throw new Error(`Expected ${count} voters, got ${JSON.stringify(voterSets)}`);
    }
    this.log(`All ${count} nodes vote`);
  }

  // Lets the command end a node by name. Only the supervisor knows whether the
  // process is still that node.
  async listen() {
    // Not under TMPDIR: a socket path has to fit in about 100 bytes.
    this.socketDirectory = mkdtempSync('/tmp/cvl-local-');
    this.control = join(this.socketDirectory, 'control.sock');
    const server = createServer((socket) => {
      socket.on('error', () => {});
      createInterface({ input: socket }).once('line', async (name) => {
        const node = this.nodes.find((candidate) => candidate.name === name);
        try {
          if (!node) {
            throw new Error('No such node.');
          }
          await this.children.kill(node.child);
          socket.end('ended\n');
        } catch (error) {
          socket.end(`${error.message}\n`);
        }
      });
    });
    await new Promise((done, fail) => server.once('error', fail).listen(this.control, done));
  }

  describe() {
    const { nodes, client, daemon, session, control } = this;
    return {
      cli: client,
      daemon,
      session,
      control,
      nodes: nodes.map(({ name, id, api, pid, config, state, runtime, log }) => ({
        name,
        id,
        api,
        pid,
        config,
        state,
        runtime,
        log,
      })),
    };
  }
}

// Kills a node of the cluster that CANAVERAL_CLUSTER describes, as a crash does.
export async function killNode({ control }, name) {
  const socket = connect(control);
  socket.setEncoding('utf8').write(`${name}\n`);
  let answer = '';
  for await (const data of socket) {
    answer += data;
  }
  if (answer !== 'ended\n') {
    throw new Error(`Could not kill ${name}: ${answer.trim()}`);
  }
}

// The first argument of the supervisor, which only this file starts.
const supervise = '--supervise';

async function supervisor({ nodes, binDir, command: [program, ...args] }) {
  // Ctrl-C and a closed terminal reach the other process, which then lets go.
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
    process.on(signal, () => {});
  }
  const released = new Promise((done) => process.once('disconnect', done));
  if (!process.connected) {
    return;
  }
  const send = (message) =>
    new Promise((done) => {
      if (process.connected) {
        process.send(message, () => done());
      } else {
        done();
      }
    });
  // An error in a callback, such as a full disk under a log, ends the cluster too.
  const broken = new Promise((_, fail) => {
    process.on('uncaughtException', fail);
  });
  const children = new Children();
  let directory;
  let cluster;
  try {
    directory = realpathSync(mkdtempSync(join(tmpdir(), 'cvl-local-')));
    cluster = new Cluster({ binDir, directory, children, log: (line) => send({ log: line }) });
    const formed = cluster
      .form(nodes)
      .then(() => cluster.listen())
      .then(async () => {
        const file = join(directory, 'cluster.json');
        writeFileSync(file, JSON.stringify(cluster.describe(), null, 2), { mode: 0o600 });
        send({
          ready: { file, cli: cluster.client, api: cluster.nodes[0].api, session: cluster.session },
        });
        if (!program) {
          return;
        }
        const command = await children.spawn(program, args, {
          detached: true,
          stdio: ['ignore', 'inherit', 'inherit'],
          env: { ...process.env, CANAVERAL_CLUSTER: file },
        });
        const [code, signal] = await once(command, 'exit');
        send({ ended: code ?? 128 + constants.signals[signal] });
      });
    await Promise.race([formed.then(() => released), released, broken]);
  } catch (error) {
    await send({ failed: error.message });
  } finally {
    await children.stop();
    for (const path of [directory, cluster?.socketDirectory]) {
      if (path) {
        rmSync(path, { recursive: true, force: true });
      }
    }
  }
}

export async function main(args, log = (line) => process.stderr.write(`${line}\n`)) {
  if (args.includes('--help') && !args.slice(0, args.indexOf('--help')).includes('--')) {
    log(usage);
    return 0;
  }
  let options;
  try {
    options = parseArgs(args);
  } catch (error) {
    log(`${error.message}\n\n${usage}`);
    return 2;
  }
  let stop;
  const stopped = new Promise((done) => {
    stop = done;
  });
  const signals = ['SIGINT', 'SIGTERM', 'SIGHUP'];
  const onSignal = (signal) => stop(128 + constants.signals[signal]);
  for (const signal of signals) {
    process.on(signal, onSignal);
  }
  const timer = setTimeout(() => {
    log(`Stopping after ${options.minutes} minutes`);
    stop(124);
  }, options.minutes * 60_000);
  const keeper = fork(fileURLToPath(import.meta.url), [supervise, JSON.stringify(options)], {
    detached: true,
    stdio: ['ignore', 'inherit', 'inherit', 'ipc'],
  });
  const ended = new Promise((done) => keeper.once('exit', done).once('error', done));
  // Also after the cluster is ready: without a supervisor there is none.
  let lost;
  const broken = new Promise((_, fail) => {
    lost = fail;
  });
  ended.then(() => lost(new Error('The supervisor ended early.')));
  keeper.on('message', (message) => {
    if (message.log) {
      log(message.log);
    }
    if (message.failed) {
      lost(new Error(message.failed));
    }
    if (message.ended !== undefined) {
      stop(message.ended);
    }
    if (message.ready && options.command.length === 0) {
      const { file, cli, api, session } = message.ready;
      log(
        `Ready: ${file}\n${cli} --api ${api} --session-file ${session} node list\nCtrl-C stops it.`,
      );
    }
  });
  try {
    return await Promise.race([stopped, broken]);
  } catch (error) {
    log(`Failed: ${error.message}`);
    return 1;
  } finally {
    clearTimeout(timer);
    if (keeper.connected) {
      keeper.disconnect();
    }
    await ended;
    for (const signal of signals) {
      process.off(signal, onSignal);
    }
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  if (args[0] === supervise && process.send) {
    await supervisor(JSON.parse(args[1]));
    process.exit(0);
  }
  process.exit(await main(args));
}
