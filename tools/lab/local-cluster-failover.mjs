// Run by local-cluster.mjs against three or five real nodes. Kills the leader
// and checks that the others elect one, keep what was written and accept more,
// then that a cluster without a majority refuses.
//
//   node tools/lab/local-cluster.mjs -- node tools/lab/local-cluster-failover.mjs
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';

import { killNode } from './local-cluster.mjs';

const cluster = JSON.parse(readFileSync(process.env.CANAVERAL_CLUSTER, 'utf8'));
const { nodes, session, daemon } = cluster;
const { token } = JSON.parse(readFileSync(session, 'utf8'));
const limit = 60_000;
const log = (line) => process.stdout.write(`${line}\n`);

async function call(node, method, path, body, operation) {
  try {
    const response = await fetch(`${node.api}/api/v1/${path}`, {
      method,
      signal: AbortSignal.timeout(8000),
      headers: {
        authorization: `Bearer ${token}`,
        'content-type': 'application/json',
        ...(operation && { 'operation-id': operation }),
      },
      ...(body && { body: JSON.stringify(body) }),
    });
    const text = await response.text();
    return { status: response.status, text, value: response.ok ? JSON.parse(text) : null };
  } catch (error) {
    return { status: 0, text: String(error.cause ?? error) };
  }
}

async function until(what, check) {
  const end = Date.now() + limit;
  let last;
  while (Date.now() < end) {
    last = await check();
    if (last?.done) {
      return last.done;
    }
    await delay(200);
  }
  throw new Error(`Timed out: ${what}: ${JSON.stringify(last)}`);
}

// The same operation goes to each node in turn until the leader answers.
function write(live, what) {
  const id = randomUUID();
  const operation = randomUUID();
  const body = { name: what, firstOwnerId: randomUUID(), setup: null };
  return until(`writing ${what}`, async () => {
    let last;
    for (const node of live) {
      last = await call(node, 'PUT', `organisations/${id}`, body, operation);
      if (last.status === 200 || last.status === 201) {
        return { done: id };
      }
      assert.ok([0, 503].includes(last.status), `${what}: ${last.status} ${last.text}`);
    }
    return last;
  });
}

const read = (live, id) =>
  until(`reading ${id}`, async () => {
    let last;
    for (const node of live) {
      last = await call(node, 'GET', `organisations/${id}`);
      if (last.status === 200) {
        return { done: last.value };
      }
    }
    return last;
  });

// What each node itself reports about Raft, read without the API.
async function raftStatus(node) {
  const { stdout } = await promisify(execFile)(daemon, [
    '--output',
    'json',
    'status',
    '--local',
    '--system',
    '--config',
    node.config,
    '--state-dir',
    node.state,
    '--runtime-dir',
    node.runtime,
  ]);
  const { raftRunning, raftLeader } = JSON.parse(stdout);
  return { running: raftRunning, ...raftLeader };
}

// The leader that every live node names in the same term. A node that lags
// behind an election still names the previous one.
const leader = (live) =>
  until('agreeing on the leader', async () => {
    const seen = await Promise.all(live.map(raftStatus));
    const [{ nodeId, term }] = seen;
    const agreed =
      nodeId &&
      seen.every((status) => status.running && status.nodeId === nodeId && status.term === term);
    const found = agreed && live.find(({ id }) => id === nodeId);
    return found ? { done: { node: found, term } } : seen;
  });

// The reports of the nodes can be seconds old, so the node they name confirms
// it before the kill. A node answers this read only after a majority confirmed
// the leader, and only the leader knows what its peers have matched. A write
// would prove nothing: a follower passes one on.
async function killLeader(live) {
  const lost = await until('a leader that a majority confirms', async () => {
    const found = await leader(live);
    const answer = await call(found.node, 'GET', 'installation/control-set');
    const leads =
      answer.status === 200 &&
      answer.value.progress.some(({ nodeId, matched }) => nodeId !== found.node.id && matched);
    return leads ? { done: found } : answer;
  });
  await killNode(cluster, lost.node.name);
  return { ...lost, live: live.filter((node) => node !== lost.node) };
}

assert.ok(nodes.length >= 3, 'Failover needs at least three nodes.');
const majority = (nodes.length + 1) / 2;
let live = nodes;
const written = [await write(live, 'before the failure')];
while (live.length > majority) {
  const lost = await killLeader(live);
  const started = Date.now();
  ({ live } = lost);
  written.push(await write(live, `after losing ${lost.node.name}`));
  log(
    `Lost leader ${lost.node.name}; the others accepted a write after ${Date.now() - started} ms`,
  );
  const { term } = await leader(live);
  assert.ok(term > lost.term, `Term ${term} does not follow ${lost.term}`);
  for (const id of written) {
    assert.equal((await read(live, id)).id, id);
  }
}
({ live } = await killLeader(live));
assert.equal(live.length, majority - 1);
await until('noticing the lost majority', async () => {
  const seen = await Promise.all(live.map(raftStatus));
  return seen.every(({ running, reason }) => running && reason === 'quorum_unavailable')
    ? { done: true }
    : seen;
});
// Every survivor has to answer: a node that is gone refuses nothing.
for (let round = 0; round < 3; round++) {
  await Promise.all(
    live.map(async (node) => {
      const { status, text } = await call(
        node,
        'PUT',
        `organisations/${randomUUID()}`,
        { name: 'without a majority', firstOwnerId: randomUUID(), setup: null },
        randomUUID(),
      );
      assert.equal(status, 503, `${node.name} without a majority: ${status} ${text}`);
    }),
  );
  await delay(1000);
}
log('Without a majority every write was refused');
