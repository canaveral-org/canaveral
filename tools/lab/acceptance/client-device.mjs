import { execFile, spawn } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { readFile, readdir, writeFile } from 'node:fs/promises';
import { request } from 'node:http';
import { basename, dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const exec = promisify(execFile);
const sessionToken = /^cnv_session_[A-Za-z0-9_-]{43}$/;
const deviceToken = /^cnv_device_[A-Za-z0-9_-]{43}$/;
const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;
const postgresName = 'cvl-acceptance-revocation';
const problemCode = /^[a-z][a-z0-9_]{0,47}$/;
const confirmationDeadlineMs = 2000;
const requestDeadlineMs = 3000;

class TrialError extends Error {}

async function readJson(path) {
  return JSON.parse(await readFile(path, 'utf8'));
}

async function authorization(path) {
  const { token } = await readJson(path);
  if (!sessionToken.test(token ?? '')) {
    throw new TrialError('test session file is invalid');
  }
  return `Bearer ${token}`;
}

async function device(path) {
  const files = (await readdir(dirname(path))).filter((name) =>
    name.startsWith(`${basename(path)}.device.`),
  );
  if (files.length !== 1) {
    throw new TrialError('expected one enrolled device file');
  }
  const { id, token, pending } = await readJson(join(dirname(path), files[0]));
  if (!uuid.test(id ?? '') || !deviceToken.test(token ?? '') || pending !== false) {
    throw new TrialError('test device was not enrolled');
  }
  return { id, header: `${id} ${token}` };
}

async function api(port, route, auth, method = 'GET', timeout = 6000) {
  const headers = { authorization: auth };
  if (method === 'DELETE') {
    headers['operation-id'] = randomUUID();
  }
  const response = await fetch(`http://127.0.0.1:${port}/api/v1${route}`, {
    headers,
    method,
    redirect: 'error',
    signal: AbortSignal.timeout(timeout),
  });
  return { status: response.status, body: response.status === 204 ? {} : await response.json() };
}

// A valid upgrade addressed directly to each control avoids a local CLI
// refusal masking what the remote voter actually enforces.
export function probeDevice(port, authority, path, auth, proof) {
  return new Promise((resolve, reject) => {
    const probe = request({
      hostname: '127.0.0.1',
      port,
      path: `/api/v1${path}`,
      method: 'GET',
      headers: {
        host: authority,
        authorization: auth,
        'canaveral-client-device': proof,
        connection: 'Upgrade',
        upgrade: 'websocket',
        'sec-websocket-version': '13',
        'sec-websocket-key': randomBytes(16).toString('base64'),
        'sec-websocket-protocol': 'canaveral.connect.device.v1',
      },
    });
    probe.on('upgrade', (_response, socket) => {
      socket.destroy();
      resolve({ status: 101 });
    });
    probe.on('response', async (response) => {
      try {
        let body = '';
        for await (const chunk of response) {
          body += chunk;
          if (body.length > 64 * 1024) {
            throw new TrialError('problem response was too large');
          }
        }
        const { code } = JSON.parse(body);
        resolve({
          status: response.statusCode,
          code: typeof code === 'string' && problemCode.test(code) ? code : 'invalid',
        });
      } catch {
        reject(new TrialError('expected a plain HTTP problem from the control node'));
      }
    });
    probe.on('error', () => reject(new TrialError('could not reach the control node')));
    probe.setTimeout(12_000, () => probe.destroy());
    probe.end();
  });
}

function postgresArgs(port, query) {
  const args = [
    '-XAtq',
    '-v',
    'ON_ERROR_STOP=1',
    '-h',
    '127.0.0.1',
    '-p',
    String(port),
    '-U',
    'nobody',
    '-d',
    'postgres',
  ];
  if (query !== undefined) {
    args.push('-c', query);
  }
  return args;
}

async function backendPid(client, output, exited) {
  const reply = once(output, 'line', { signal: AbortSignal.timeout(4000) });
  client.stdin.write('select pg_backend_pid();\n');
  try {
    const [pid] = await Promise.race([reply, exited.then(() => [])]);
    if (/^[1-9]\d*$/.test(pid ?? '')) {
      return pid;
    }
  } catch {
    // Report the trial failure without passing child output to diagnostics.
  }
  throw new TrialError('the other device could not query its PostgreSQL connection');
}

async function observeActive(port, exited) {
  const query = `select 1 from pg_stat_activity where application_name = '${postgresName}' and state = 'active'`;
  const deadline = performance.now() + 10_000;
  while (!exited() && performance.now() < deadline) {
    try {
      const { stdout } = await exec('psql', postgresArgs(port, query), { timeout: 3000 });
      if (stdout.trim() === '1') {
        return;
      }
    } catch {
      // The separate observer must prove a real query before removal.
    }
    await sleep(100);
  }
  throw new TrialError('the measured PostgreSQL connection never reached an active query');
}

async function removeAcrossVoters(context, route, proof, auth, marker) {
  // Keep the connection through a different enrollment open across removal.
  const survivor = spawn('psql', postgresArgs(19_808), {
    stdio: ['pipe', 'pipe', 'ignore'],
    env: { ...process.env, PGCONNECT_TIMEOUT: '4' },
  });
  const output = createInterface({ input: survivor.stdout });
  const survivorClosed = once(survivor, 'close');
  survivorClosed.catch(() => {});
  survivor.stdin.on('error', () => {});

  const client = spawn('psql', postgresArgs(context.listen, 'select pg_sleep(60)'), {
    stdio: 'ignore',
    env: { ...process.env, PGAPPNAME: postgresName, PGCONNECT_TIMEOUT: '4' },
  });
  let ended;
  const closed = new Promise((resolve, reject) => {
    client.once('error', reject);
    client.once('exit', (code, signal) => {
      ended = { code, signal, at: performance.now() };
      resolve(ended);
    });
  });
  closed.catch(() => {});
  try {
    const survivorPid = await backendPid(survivor, output, survivorClosed);
    await observeActive(context.listen, () => ended);
    const baseline = await probeVoters(context, route, auth, proof, 'before');
    if (!baseline.every((reply) => reply.status === 101)) {
      throw new TrialError('all three controls must accept the same device before removal');
    }
    const requested = performance.now();
    let removed;
    try {
      removed = await api(
        context.voters[1],
        `/me/devices/${proof.id}`,
        auth,
        'DELETE',
        requestDeadlineMs,
      );
    } catch (error) {
      if (error.name !== 'TimeoutError') {
        throw error;
      }
      throw new TrialError(
        'the removal request timed out after 3000 ms; the device may have been removed',
      );
    }
    const confirmed = performance.now();
    if (removed.status !== 204) {
      throw new TrialError('second control did not remove the device');
    }
    await writeFile(marker, '204\n', { mode: 0o600 });
    const remaining = Math.min(confirmationDeadlineMs, requestDeadlineMs - (confirmed - requested));
    const end = await Promise.race([closed, sleep(Math.max(0, remaining), null, { ref: false })]);
    if (!end) {
      console.log('stream_control=1 removal_control=2 exit=pending');
      throw new TrialError('the open connection survived the removal deadline');
    }
    const afterRequest = Math.ceil(end.at - requested);
    const afterConfirmation = Math.max(0, Math.ceil(end.at - confirmed));
    console.log(
      `stream_control=1 removal_control=2 exit=${end.code ?? 'signal'} request_to_end_ms=${afterRequest} confirmation_to_end_ms=${afterConfirmation}`,
    );
    if (
      end.at < requested ||
      end.signal ||
      end.code === 0 ||
      afterRequest > requestDeadlineMs ||
      afterConfirmation > confirmationDeadlineMs
    ) {
      throw new TrialError(
        'the active PostgreSQL connection did not fail within the removal deadline',
      );
    }
    if ((await backendPid(survivor, output, survivorClosed)) !== survivorPid) {
      throw new TrialError('the other device must keep the same PostgreSQL connection');
    }
    console.log('other_device_same_connection=1');
  } finally {
    if (!ended) {
      client.kill('SIGKILL');
    }
    output.close();
    survivor.kill();
    await Promise.allSettled([closed, survivorClosed]);
  }
}

async function probeVoters(context, route, auth, proof, phase) {
  // The local SSH listener port selects a voter. Every daemon still expects
  // its configured API authority in the WebSocket Host header.
  const authority = `127.0.0.1:${context.voters[0]}`;
  const replies = await Promise.all(
    context.voters.map((port) =>
      probeDevice(port, authority, route, auth, proof.header).catch(() => ({
        status: 'unavailable',
      })),
    ),
  );
  for (const [index, reply] of replies.entries()) {
    console.log(
      `phase=${phase} control=${index + 1} http_status=${reply.status} problem=${reply.code ?? 'none'}`,
    );
  }
  return replies;
}

async function removedEverywhere(context, route, auth, proof) {
  const replies = await probeVoters(context, route, auth, proof, 'after');
  if (!replies.every((reply) => reply.status === 401 && reply.code === 'client_device_revoked')) {
    throw new TrialError('each of the three controls must refuse the removed device');
  }
}

export async function requireDeviceListenerRevocation(log, timeout = 5000) {
  const deadline = performance.now() + timeout;
  do {
    const lines = (await readFile(log, 'utf8')).split(/\r?\n/);
    let lastError;
    for (const line of lines.toReversed()) {
      try {
        const problem = JSON.parse(line);
        if (typeof problem?.code !== 'string') {
          continue;
        }
        lastError = problem.code;
        break;
      } catch {
        // Ignore non-JSON diagnostics and a line the client is still writing.
      }
    }
    if (lastError === 'client_device_revoked') {
      return;
    }
    await sleep(Math.max(0, Math.min(100, deadline - performance.now())));
  } while (performance.now() < deadline);
  throw new TrialError('the local client did not report client_device_revoked within the deadline');
}

export async function projectMemberHistory(port, history, member, account) {
  const denied = await api(port, history, member);
  if (denied.status !== 404 || denied.body.code !== 'not_found') {
    throw new TrialError('the ordinary project member must be refused full project history');
  }
  const deadline = performance.now() + 35_000;
  do {
    const personal = await api(port, `${history}/mine`, member);
    if (
      personal.status !== 200 ||
      !Array.isArray(personal.body.items) ||
      personal.body.items.some(
        (row) => row.principal?.kind !== 'account' || row.principal.id !== account,
      )
    ) {
      throw new TrialError(
        'personal history must contain only rows for the signed-in project member',
      );
    }
    if (personal.body.items.length > 0) {
      return { projectStatus: denied.status, personalRows: personal.body.items.length };
    }
    await sleep(500);
  } while (performance.now() < deadline);
  throw new TrialError('the ordinary project member never saw a personal history row');
}

async function historyVisibility(context, base, proof) {
  const admin = await authorization(context.admin);
  const other = await authorization(context.otherProjectMember);
  const memberAccount = (await readFile(`${context.member}.account`, 'utf8')).trim();
  if (!uuid.test(memberAccount)) {
    throw new TrialError('the ordinary project member account ID is invalid');
  }
  const member = await authorization(context.member);
  const history = `${base}/client-connections`;
  const deadline = performance.now() + 35_000;
  let closed;
  do {
    const reply = await api(context.voters[0], `${history}?limit=200`, admin);
    if (reply.status !== 200 || !Array.isArray(reply.body.items)) {
      throw new TrialError('the project admin could not read connection history');
    }
    closed = reply.body.items.find(
      (row) =>
        row.deviceId === proof.id &&
        row.serviceId === context.service &&
        row.port === 'pg' &&
        row.principal?.kind === 'account' &&
        row.principal?.id === context.account &&
        row.endReason === 'client_device_revoked' &&
        row.endedAt >= row.startedAt &&
        row.bytesFromClient > 0 &&
        row.bytesToClient > 0,
    );
    if (!closed) {
      await sleep(500);
    }
  } while (!closed && performance.now() < deadline);
  if (!closed) {
    throw new TrialError(
      'the admin never saw a completed revocation record with traffic in both directions',
    );
  }
  const visibility = await projectMemberHistory(context.voters[0], history, member, memberAccount);
  console.log(
    `member_project_http_status=${visibility.projectStatus} member_own_rows=${visibility.personalRows}`,
  );
  // A positive view of the member's own project rules out a bad sign-in.
  const home = `/organisations/${context.org}/projects/${context.otherProject}`;
  const own = await api(context.voters[0], home, other);
  const denied = await api(context.voters[0], history, other);
  const personal = await api(context.voters[0], `${history}/mine`, other);
  console.log(
    `admin_records=1 from_client_bytes=${closed.bytesFromClient} to_client_bytes=${closed.bytesToClient} other_project_http_status=${denied.status} personal_rows=${personal.body.items?.length ?? -1}`,
  );
  if (
    own.status !== 200 ||
    own.body.id !== context.otherProject ||
    !(
      (denied.status === 403 && denied.body.code === 'forbidden') ||
      (denied.status === 404 && denied.body.code === 'not_found')
    ) ||
    personal.status !== 200 ||
    !Array.isArray(personal.body.items) ||
    personal.body.items.length > 0
  ) {
    throw new TrialError('a member of another project must not see the admin history');
  }
}

async function main(mode, path, listenerLog) {
  const context = await readJson(path);
  if (
    !Array.isArray(context.voters) ||
    context.voters.length !== 3 ||
    new Set(context.voters).size !== 3 ||
    [...context.voters, context.listen].some(
      (port) => !Number.isInteger(port) || port < 1024 || port > 65_535,
    ) ||
    [context.org, context.project, context.service, context.account, context.otherProject].some(
      (id) => !uuid.test(id ?? ''),
    )
  ) {
    throw new TrialError('invalid installed device trial addresses');
  }
  const proof = await device(context.session);
  const auth = await authorization(context.session);
  const base = `/organisations/${context.org}/projects/${context.project}`;
  const route = `${base}/services/${context.service}/ports/pg/connect`;
  if (mode === 'remove') {
    return removeAcrossVoters(context, route, proof, auth, `${path}.removed`);
  }
  if (mode === 'refused') {
    await requireDeviceListenerRevocation(listenerLog);
    console.log('device_listener_problem=client_device_revoked');
    return removedEverywhere(context, route, auth, proof);
  }
  if (mode === 'history') {
    return historyVisibility(context, base, proof);
  }
  throw new TrialError('unknown installed device trial');
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    await main(process.argv[2], process.argv[3], process.argv[4]);
  } catch (error) {
    // All deliberate failures above use static messages. Never echo native
    // request errors, credential files, response bodies or child arguments.
    console.error(
      error instanceof TrialError ? error.message : 'could not complete installed device trial',
    );
    process.exitCode = 1;
  }
}
