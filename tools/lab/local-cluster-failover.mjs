// Run by local-cluster.mjs against three or five real nodes. Kills the leader
// and checks that the others elect one, keep what was written and accept more,
// then that a cluster without a majority refuses.
//
//   node tools/lab/local-cluster.mjs -- node tools/lab/local-cluster-failover.mjs
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';

const { nodes, session } = JSON.parse(readFileSync(process.env.CANAVERAL_CLUSTER, 'utf8'));
const { token } = JSON.parse(readFileSync(session, 'utf8'));
const limit = 60_000;
const log = line => process.stdout.write(`${line}\n`);

async function call(node, method, path, body, operation) {
  try {
    const response = await fetch(`${node.api}/api/v1/${path}`, {
      method, signal: AbortSignal.timeout(8000),
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json',
        ...(operation && { 'operation-id': operation }) },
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
    if (last?.done) return last.done;
    await delay(200);
  }
  throw new Error(`Timed out: ${what}: ${JSON.stringify(last)}`);
}

// The same operation goes to each node in turn until the leader answers.
function write(live, what) {
  const id = randomUUID(), operation = randomUUID();
  const body = { name: what, firstOwnerId: randomUUID(), setup: null };
  return until(`writing ${what}`, async () => {
    let last;
    for (const node of live) {
      last = await call(node, 'PUT', `organisations/${id}`, body, operation);
      if (last.status === 200 || last.status === 201) return { done: id };
      assert.ok([0, 503].includes(last.status), `${what}: ${last.status} ${last.text}`);
    }
    return last;
  });
}

const read = (live, id) => until(`reading ${id}`, async () => {
  let last;
  for (const node of live) {
    last = await call(node, 'GET', `organisations/${id}`);
    if (last.status === 200) return { done: last.value };
  }
  return last;
});

const leader = live => until('finding the leader', async () => {
  let last;
  for (const node of live) {
    last = await call(node, 'GET', 'installation/control-set');
    // `current` names the leader of the last membership change. The entry a node
    // applied last names the leader that wrote it.
    const leaders = last.status === 200 ? last.value.progress.map(({ applied }) => applied?.leader) : [];
    const found = live.find(({ id }) => leaders.includes(id));
    if (found) return { done: found };
  }
  return last;
});

async function kill(node) {
  process.kill(node.pid, 'SIGKILL');
  await until(`${node.name} ending`, async () => ({ done: (await call(node, 'GET', 'installation/control-set')).status === 0 }));
}

assert.ok(nodes.length >= 3, 'Failover needs at least three nodes.');
let live = nodes;
const before = await write(live, 'before the failure');
while (live.length > (nodes.length + 1) / 2) {
  const lost = await leader(live);
  await kill(lost);
  const started = Date.now();
  live = live.filter(node => node !== lost);
  const after = await write(live, `after losing ${lost.name}`);
  log(`Lost leader ${lost.name}; the others accepted a write after ${Date.now() - started} ms`);
  for (const id of [before, after]) assert.equal((await read(live, id)).id, id);
}
await kill(await leader(live));
live = live.filter(node => { try { process.kill(node.pid, 0); return true; } catch { return false; } });
// Longer than an election, so a refusal is not only a leader still missing.
const end = Date.now() + 10_000;
while (Date.now() < end) {
  for (const node of live) {
    const { status, text } = await call(node, 'PUT', `organisations/${randomUUID()}`,
      { name: 'without a majority', firstOwnerId: randomUUID(), setup: null }, randomUUID());
    assert.ok([0, 503].includes(status), `A minority accepted a write: ${status} ${text}`);
  }
  await delay(500);
}
log('Without a majority every write was refused');
