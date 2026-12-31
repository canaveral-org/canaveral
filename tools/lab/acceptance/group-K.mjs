import { spawn, execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';

import { guestProcessLimit } from './diagnostics.mjs';

const [, , org, project, host, address, scratch, keyFile] = process.argv;
const { CVL_CLI, CVL_PORT, CVL_SESSION, CVL_SSH, CVL_IMAGE, CVL_RESULTS } = process.env;
const api = `http://127.0.0.1:${CVL_PORT}`;
const cliScope = ['--organisation', org, '--project', project];
const run = promisify(execFile);
class TrialFailure extends Error {}
const checkState = (condition, message) => {
  if (!condition) {
    throw new TrialFailure(message);
  }
};
const now = () => new Date().toISOString();
const bootId = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
const normal = 3;
const high = 2;
const low = 4;
const image = 'priority-trial';
const states = new Set([
  'waiting',
  'admitted',
  'ready',
  'preemption_notice',
  'pausing',
  'paused',
  'resuming',
  'released',
  'expired',
  'preempted',
  'destroyed',
  'failed',
  'cancelled',
  'deadline_passed',
  'refused',
  'desired',
  'deleting',
  'deleted',
  'offered',
  'not_offered',
]);
let agent;
let current;

function safeCode(value) {
  return typeof value === 'string' &&
    /^[a-z][a-z0-9_]{0,63}$/.test(value) &&
    !/^cnv_(key|lease|session)_/.test(value)
    ? value
    : null;
}

function answer(operation, status, code, state) {
  return {
    operation,
    status: Number.isInteger(status) && status >= 100 && status <= 599 ? status : null,
    code: safeCode(code),
    state: states.has(state) ? state : null,
  };
}

function problem(operation, value, state, status) {
  const refusal = value?.cause ?? value;
  return answer(operation, status ?? refusal?.status, refusal?.apiCode ?? refusal?.code, state);
}

function elapsed(since) {
  return Math.round(performance.now() - since);
}

async function step(name, waitingFor, work, setup = false) {
  const previous = current;
  const observation = {
    step: name,
    waitingFor,
    started: performance.now(),
    setup,
    lastApi: null,
    retryCount: 0,
  };
  current = observation;
  try {
    return await work();
  } catch (error) {
    const failure =
      error instanceof TrialFailure ? error : new TrialFailure('unexpected trial error');
    failure.evidence ??= {
      step: name,
      waitingFor,
      elapsedMs: elapsed(observation.started),
      lastApi: observation.lastApi,
      retryCount: observation.retryCount,
      ...(observation.placementCode ? { placementCode: observation.placementCode } : {}),
      ...(observation.commandLimit ? { commandLimit: observation.commandLimit } : {}),
    };
    throw failure;
  } finally {
    if (previous && observation.lastApi) {
      previous.lastApi = observation.lastApi;
    }
    current = previous;
  }
}

async function request(operation, attempt, replaySafe = false) {
  const observation = current;
  for (let turn = 0; ; ++turn) {
    const result = await attempt();
    observation.lastApi = result.answer;
    if (result.ok) {
      return result.value;
    }
    if (
      observation.setup &&
      replaySafe &&
      result.answer.status === 503 &&
      result.answer.code === 'unavailable' &&
      turn < 3
    ) {
      ++observation.retryCount;
      console.log(
        JSON.stringify({
          group: 'K',
          event: 'setup retry',
          step: observation.step,
          waitingFor: observation.waitingFor,
          elapsedMs: elapsed(observation.started),
          lastApi: result.answer,
          retryCount: observation.retryCount,
        }),
      );
      await delay(700);
      continue;
    }
    throw new TrialFailure(`${operation} failed`);
  }
}

const following = new AbortController();

async function cli(section, ...args) {
  return limitedCli({ timeout: 25_000 }, section, ...args);
}

async function limitedCli(limits, section, ...args) {
  const operation = section === 'work' ? 'work' : `${section} ${args[0]}`;
  const read = section === 'work' || args[0] === 'show' || args[0] === 'explain';
  return request(
    operation,
    async () => {
      let stdout;
      try {
        ({ stdout } = await run(
          CVL_CLI,
          [
            '--api',
            api,
            '--session-file',
            CVL_SESSION,
            '--output',
            'json',
            section,
            ...(['node', 'work'].includes(section) ? [] : cliScope),
            ...args,
          ],
          limits,
        ));
      } catch (error) {
        // The subprocess can include credentials, addresses and response text.
        // Extract individual protocol fields and discard both output streams.
        let refusal;
        try {
          refusal = JSON.parse(error.stderr);
        } catch {
          // Without a JSON refusal on stderr, the failure is classified below.
        }
        return {
          answer: refusal
            ? problem(operation, refusal)
            : answer(operation, null, error.killed ? 'client_timeout' : 'cli_failed'),
        };
      }
      let value;
      try {
        value = JSON.parse(stdout);
      } catch {
        return { answer: answer(operation, null, 'invalid_cli_response') };
      }
      return {
        ok: true,
        value,
        answer: answer(operation, read ? 200 : null, value.refusal, value.state),
      };
    },
    read,
  );
}

function openAgent(key) {
  const agent = spawn(CVL_CLI, ['--api', api, 'mcp', ...cliScope], {
    env: { ...process.env, CANAVERAL_MCP_PROJECT_KEY: key },
    stdio: ['pipe', 'pipe', 'ignore'],
  });
  const reader = createInterface({ input: agent.stdout });
  const replies = reader[Symbol.asyncIterator]();
  agent.on('error', () => reader.close());
  agent.stdin.on('error', () => reader.close());
  let id = 0;
  const call = (name, args) =>
    request(
      name,
      async () => {
        const timeout = setTimeout(() => agent.kill('SIGKILL'), 30_000);
        try {
          ++id;
          agent.stdin.write(
            `${JSON.stringify({
              jsonrpc: '2.0',
              id,
              method: 'tools/call',
              params: {
                name,
                arguments: args,
                _meta: {
                  'io.modelcontextprotocol/protocolVersion': '2026-07-28',
                  'io.modelcontextprotocol/clientCapabilities': {},
                },
              },
            })}\n`,
          );
          const line = await replies.next();
          if (line.done) {
            return { answer: answer(name, null, 'mcp_connection_closed') };
          }
          let reply;
          try {
            reply = JSON.parse(line.value);
          } catch {
            return { answer: answer(name, null, 'invalid_mcp_response') };
          }
          const result = reply.result?.structuredContent;
          if (reply.id !== id || !result) {
            return {
              answer: answer(
                name,
                null,
                reply.error?.code === -32_602 ? 'invalid_mcp_arguments' : 'invalid_mcp_response',
              ),
            };
          }
          if (result.code || result.value === undefined) {
            return { answer: problem(name, result, result.value?.state) };
          }
          return {
            ok: true,
            value: result.value,
            answer: answer(
              name,
              result.status ?? (name === 'environment_status' ? 200 : null),
              null,
              result.value?.state,
            ),
          };
        } finally {
          clearTimeout(timeout);
        }
      },
      name === 'environment_request' && Boolean(args.operationId),
    );
  return {
    call,
    close() {
      reader.close();
      agent.stdin.end();
      agent.kill();
    },
  };
}

const mutations = new Map();

function offersImage(key) {
  const operation = 'list ephemeral choices';
  return request(
    operation,
    async () => {
      let response;
      let body;
      try {
        response = await fetch(
          `${api}/api/v1/organisations/${org}/projects/${project}/ephemeral-choices`,
          {
            headers: { Authorization: `ProjectKey ${key}` },
            redirect: 'error',
            signal: AbortSignal.timeout(10_000),
          },
        );
        body = await response.json();
      } catch {
        return {
          answer: answer(
            operation,
            response?.status,
            response ? 'invalid_api_response' : 'transport_unavailable',
          ),
        };
      }
      if (!response.ok) {
        return { answer: problem(operation, body, undefined, response.status) };
      }
      if (!Array.isArray(body.items)) {
        return { answer: answer(operation, response.status, 'invalid_api_response') };
      }
      const offered = body.items.some(
        (item) =>
          item.image === image && item.kind === 'linux_sandbox' && item.architecture === 'x86_64',
      );
      return {
        ok: true,
        value: offered,
        answer: answer(operation, response.status, null, offered ? 'offered' : 'not_offered'),
      };
    },
    true,
  );
}

async function commandLimit(leaseId, mutation) {
  if (!bootId.test(leaseId)) {
    return { serial: 'unavailable' };
  }
  // A sandbox's provider directory is named after its lease. The serial
  // file is replaced on each boot. Its contents are never printed.
  const path = `/var/lib/canaveral-microvm/machines/${leaseId}/serial.log`;
  try {
    const { stdout } = await run(
      CVL_SSH,
      [address, 'sudo', '-n', 'tail', '-c', '65536', '--', path],
      { timeout: 5000, maxBuffer: 128 * 1024 },
    );
    const limit = guestProcessLimit(stdout, mutation);
    return limit ? { serial: 'matched', ...limit } : { serial: 'no_limit_record' };
  } catch {
    return { serial: 'unavailable' };
  }
}

async function script(value, program) {
  const { call } = agent;
  const target = { requestId: value.id, leaseId: value.lease.id };
  const { channel } = await call('capabilities_list', target);
  const mutation = (mutations.get(target.leaseId) ?? 0) + 1;
  mutations.set(target.leaseId, mutation);
  const command = await call('commands_run', {
    ...target,
    channel,
    operationId: randomUUID(),
    mutation,
    program: '/bin/sh',
    args: ['-ec', program],
    env: {},
    cwd: '',
    stdin: '',
    timeout_ms: 10_000,
    waitMs: 10_000,
  }).catch(async (error) => {
    if (current.lastApi?.code === 'limit_exceeded') {
      current.commandLimit = { mutation, ...(await commandLimit(target.leaseId, mutation)) };
    }
    throw error;
  });
  const result = command.result;
  checkState(
    result?.code === 0 && typeof result.stdout?.data === 'string',
    'sandbox command failed',
  );
  checkState(
    [result.stdout, result.stderr].every(
      (stream) =>
        stream?.eof === true &&
        Number.isSafeInteger(stream.offset) &&
        Number.isSafeInteger(stream.size),
    ),
    'sandbox command result was incomplete',
  );
  await call('commands_inspect', {
    ...target,
    channel,
    command: command.command,
    stdout: result.stdout.offset + result.stdout.size,
    stderr: result.stderr.offset + result.stderr.size,
  });
  return result.stdout.data.trim().split('\n');
}

async function until(description, seconds, read) {
  const end = performance.now() + seconds * 1000;
  do {
    const value = await read();
    if (value) {
      return value;
    }
    await delay(400);
  } while (performance.now() < end);
  throw new TrialFailure(`timed out waiting for ${description}`);
}

function show(id) {
  return cli('environment', 'show', id);
}

async function state(id, wanted) {
  return until(wanted, 100, async () => {
    const row = await show(id);
    checkState(
      row.state === wanted ||
        ![
          'refused',
          'cancelled',
          'deadline_passed',
          'expired',
          'failed',
          'destroyed',
          'preempted',
        ].includes(row.state),
      'sandbox reached a terminal state',
    );
    return row.state === wanted && row;
  });
}

async function submit(level, cpuMillicores = 1000) {
  const requestId = randomUUID();
  await agent.call('environment_request', {
    requestId,
    operationId: randomUUID(),
    kind: 'linux_sandbox',
    workloadKind: 'general',
    image,
    imageSource: 'installation',
    architecture: 'x86_64',
    resources: { cpuMillicores, memoryBytes: 256 << 20, diskBytes: 128 << 20, gpuMemoryBytes: 0 },
    durationSeconds: 900,
    access: [],
    level,
    preemptible: false,
    queueTtlSeconds: 300,
  });
  return requestId;
}

async function runsOnHost(row) {
  const work = await cli('work');
  checkState(
    work.running.some((entry) => entry.work.id === row.id && entry.nodeId === host),
    'sandbox started on the wrong host',
  );
}

async function fill(slot, level = normal) {
  const id = await step(
    `request ${slot} sandbox`,
    'sandbox request accepted',
    () => submit(level),
    true,
  );
  const row = await step(
    `start ${slot} sandbox`,
    'sandbox ready',
    async () => {
      try {
        return await state(id, 'ready');
      } catch (error) {
        const lastApi = current.lastApi;
        if (lastApi?.state === 'waiting') {
          try {
            current.placementCode = safeCode((await cli('environment', 'explain', id)).reason);
          } catch {
            // The placement code only adds detail to the failure.
          }
          current.lastApi = lastApi;
        }
        throw error;
      }
    },
    true,
  );
  return step(`seed ${slot} sandbox`, 'workspace file written and guest boot ID read', async () => {
    await runsOnHost(row);
    const marker = `priority-trial-${slot}`;
    const [boot] = await script(
      row,
      `printf '%s\n' ${marker} >priority-trial.txt; sync; cat /proc/sys/kernel/random/boot_id`,
    );
    checkState(bootId.test(boot), 'missing first guest boot ID');
    return { row, marker, boot };
  });
}

async function inspect(sandbox, row, expectReboot) {
  checkState(row.lease?.id === sandbox.row.lease.id, 'sandbox lease changed');
  const [marker, boot] = await script(
    row,
    'cat priority-trial.txt /proc/sys/kernel/random/boot_id',
  );
  checkState(marker === sandbox.marker, 'workspace file changed');
  checkState(
    bootId.test(boot) && (boot !== sandbox.boot) === expectReboot,
    'unexpected guest boot ID',
  );
  return boot;
}

async function release(row) {
  await agent.call('environment_release', {
    requestId: row.id,
    generation: row.generation,
    operationId: randomUUID(),
  });
  await state(row.id, 'destroyed');
}

async function observeNotice(sandboxes, victim) {
  const notice = await step('wait for notice', 'one owner notice', () =>
    until('one owner notice', 120, async () => {
      const rows = await Promise.all(sandboxes.map((sandbox) => show(sandbox.row.id)));
      checkState(
        rows.every((row) => ['ready', 'preemption_notice'].includes(row.state)),
        'sandbox stopped before its notice was observed',
      );
      const indices = rows.flatMap((row, i) => (row.state === 'preemption_notice' ? [i] : []));
      checkState(indices.length <= 1, 'more than one sandbox received notice');
      if (indices.length === 0) {
        return;
      }
      const i = indices[0];
      checkState(sandboxes[i] === victim, 'Normal sandbox received notice ahead of Low');
      const row = await agent.call('environment_status', { requestId: rows[i].id });
      checkState(
        row.state === 'preemption_notice' &&
          row.lease?.priorityInterrupted === true &&
          Number.isSafeInteger(row.logicalTime) &&
          Number.isSafeInteger(row.lease.noticeDeadline) &&
          row.logicalTime < row.lease.noticeDeadline,
        'sandbox owner did not receive a notice and deadline',
      );
      return { victim: sandboxes[i], other: sandboxes[1 - i], row, noticedAt: now() };
    }),
  );
  await step('check guest during notice', 'same guest boot and workspace', () =>
    inspect(notice.victim, notice.row, false),
  );
  return notice;
}

async function observePause(notice) {
  const row = await step('wait for pause', 'sandbox stopped and waiting to resume', () =>
    state(notice.row.id, 'resuming'),
  );
  checkState(
    row.lease.id === notice.row.lease.id && Number.isSafeInteger(row.lease.keptUntil),
    'paused files or lease were not kept',
  );
  const work = await cli('work');
  const pausedSince = work.waiting.find(
    (entry) => entry.work.id === row.id && entry.priorityInterruption === 'paused',
  )?.since;
  checkState(
    Number.isSafeInteger(pausedSince) && pausedSince >= notice.row.lease.noticeDeadline,
    'sandbox paused before its notice deadline',
  );
  // The owner observes the closed lease key before the same lease boots again.
  await agent.call('environment_status', { requestId: row.id });
  mutations.delete(row.lease.id);
  checkState((await show(notice.other.row.id)).state === 'ready', 'the other sandbox stopped');
  return pausedSince;
}

async function observeResume(notice, pausedSince, higherReadyAt, higherEndedAt) {
  const row = await step('wait for automatic resume', 'sandbox ready with its original lease', () =>
    state(notice.row.id, 'ready'),
  );
  const resumedAt = now();
  await runsOnHost(row);
  const after = await step(
    'inspect resumed sandbox',
    'files and a fresh guest boot on the original lease',
    () => inspect(notice.victim, row, true),
  );
  await step(
    'inspect uninterrupted sandbox',
    'files and the same guest boot throughout the pause',
    async () => inspect(notice.other, await show(notice.other.row.id), false),
  );
  return {
    noticeSeenAt: notice.noticedAt,
    noticeDeadline: notice.row.lease.noticeDeadline,
    pausedSince,
    higherReadyAt,
    higherEndedAt,
    resumedAt,
    bootBefore: notice.victim.boot,
    bootAfter: after,
    sameLease: true,
    filesKept: true,
    pauses: 1,
  };
}

async function admitChallenger(sandboxes, level) {
  const id = await step('request challenger', 'higher-priority request accepted', () =>
    submit(level),
  );
  const notice = await observeNotice(sandboxes, sandboxes[1]);
  const pausedSince = await observePause(notice);
  const higher = await step('start challenger', 'higher-priority sandbox ready', () =>
    state(id, 'ready'),
  );
  const higherReadyAt = now();
  await runsOnHost(higher);
  checkState(
    higher.lease.admittedAt >= pausedSince,
    'challenger started before the pause returned capacity',
  );
  const [higherBoot] = await script(higher, 'cat /proc/sys/kernel/random/boot_id');
  checkState(bootId.test(higherBoot), 'challenger did not boot');
  return { notice, pausedSince, higher, higherReadyAt, higherBoot };
}

function report(check, status, measurement) {
  const row = JSON.stringify({ group: 'K', check, status, measurement });
  appendFileSync(CVL_RESULTS, `${row}\n`);
  console.log(row);
}

async function checked(name, runCheck) {
  try {
    report(name, 'pass', JSON.stringify(await step(name, name, runCheck)));
  } catch (error) {
    report(name, 'fail', JSON.stringify({ ...error.evidence, reason: error.message }));
    throw error;
  }
}

async function remainsWaiting(waiter, slots) {
  return step(
    'watch queued request',
    'request waits and active sandboxes keep running for 18 seconds',
    async () => {
      const evidence = await waitingWithoutNotice(waiter, slots, 18);
      await cancelWaiting(waiter);
      return evidence;
    },
  );
}

async function waitingWithoutNotice(waiter, slots, seconds) {
  const started = now();
  const end = performance.now() + seconds * 1000;
  do {
    const rows = await Promise.all([show(waiter), ...slots.map((slot) => show(slot.id))]);
    checkState(rows[0].state === 'waiting', 'the challenger left the queue');
    checkState(
      rows
        .slice(1)
        .every(
          (row, i) =>
            row.state === 'ready' &&
            row.lease.id === slots[i].lease.id &&
            row.lease.noticeDeadline == null,
        ),
      'an occupied slot received notice or stopped',
    );
    await delay(400);
  } while (performance.now() < end);
  return { started, ended: now(), seconds, interruptions: 0 };
}

async function cancelWaiting(waiter) {
  const row = await show(waiter);
  checkState(row.state === 'waiting', 'the challenger stopped waiting before cancellation');
  await agent.call('environment_cancel', {
    requestId: waiter,
    generation: row.generation,
    operationId: randomUUID(),
  });
}

try {
  await checked('sandbox worker offers the trial image', async () => {
    const key = await step('read project key', 'private trial project key present', () => {
      let value;
      try {
        value = readFileSync(keyFile, 'utf8').trim();
      } catch {
        // A missing key file fails the state check below.
      }
      checkState(value, 'could not read the trial project key');
      return value;
    });
    await step(
      'wait for the worker offer',
      'trial Linux sandbox image advertised to the project key',
      () => until('trial Linux sandbox image offer', 120, () => offersImage(key)),
      true,
    );
    agent = openAgent(key);
    return { imageOffered: true };
  });
  let sandboxes;
  await checked('two Normal sandboxes start', async () => {
    sandboxes = [await fill('first'), await fill('second')];
    return { bootIds: sandboxes.map((sandbox) => sandbox.boot), sameHost: true };
  });
  await checked('equal sandboxes keep running', async () => {
    const equal = await remainsWaiting(
      await submit(normal),
      sandboxes.map((sandbox) => sandbox.row),
    );
    for (const sandbox of sandboxes) {
      await inspect(sandbox, await show(sandbox.row.id), false);
    }
    return equal;
  });
  await checked('higher sandbox gets room and the paused sandbox resumes', async () => {
    await step('free the second sandbox slot', 'second Normal sandbox destroyed', () =>
      release(sandboxes[1].row),
    );
    sandboxes[1] = await fill('Low', low);
    const { notice, pausedSince, higher, higherReadyAt, higherBoot } = await admitChallenger(
      sandboxes,
      high,
    );
    await checked('higher sandboxes keep running', async () => {
      const evidence = await remainsWaiting(await submit(normal), [notice.other.row, higher]);
      checkState(
        (await script(higher, 'cat /proc/sys/kernel/random/boot_id'))[0] === higherBoot,
        'higher sandbox rebooted',
      );
      return { ...evidence, sameBoot: true };
    });
    checkState(
      (await show(notice.row.id)).state === 'resuming',
      'paused sandbox tried to resume while its room was still occupied',
    );
    await release(higher);
    const evidence = await observeResume(notice, pausedSince, higherReadyAt, now());
    notice.victim.boot = evidence.bootAfter;
    return { ...evidence, higherBoot, pausedLevel: 'Low', otherLevel: 'Normal' };
  });
  await checked('Normal sandbox gets room from Low and the paused sandbox resumes', async () => {
    const { notice, pausedSince, higher, higherReadyAt, higherBoot } = await admitChallenger(
      sandboxes,
      normal,
    );
    checkState(
      (await show(notice.row.id)).state === 'resuming',
      'Low sandbox tried to resume while its room was still occupied',
    );
    await release(higher);
    const evidence = await observeResume(notice, pausedSince, higherReadyAt, now());
    notice.victim.boot = evidence.bootAfter;
    return { ...evidence, higherBoot, pausedLevel: 'Low', otherLevel: 'Normal' };
  });
  await checked('higher service gets room and the paused sandbox resumes', async () => {
    // The budgets were valid on three online CPUs. Remove one CPU from the
    // disposable host so its separate sandbox and service budgets now compete.
    await step('reduce host capacity', 'spare CPU taken offline', async () => {
      try {
        await run(
          CVL_SSH,
          [address, 'sudo', '-n', 'sh', '-ec', 'echo 0 >/sys/devices/system/cpu/cpu2/online'],
          { timeout: 15_000 },
        );
      } catch {
        throw new TrialFailure('could not offline the spare CPU on the disposable host');
      }
    });
    await step('wait for capacity report', 'committed two-CPU inventory', () =>
      until(
        'committed two-CPU inventory',
        150,
        async () => (await cli('node', 'show', host)).inventory.logicalCpus === 2,
      ),
    );
    const spec = join(scratch, 'priority-service.json');
    writeFileSync(
      spec,
      JSON.stringify({
        stack: 'priority-trial',
        services: {
          probe: {
            architecture: 'x86_64',
            containers: {
              probe: {
                image: CVL_IMAGE,
                cpu: '1',
                memory: '32MiB',
                command: ['/bin/sh', '-ec'],
                args: ['exec sleep 900'],
              },
            },
          },
        },
      }),
    );
    // The command follows its release to the end, and this release first waits
    // for the pause. Watch the sandbox while the command runs.
    const applying = limitedCli(
      { timeout: 240_000, signal: following.signal },
      'stack',
      'apply',
      spec,
      '--yes',
    ).then(
      (value) => ({ value }),
      (error) => ({ error }),
    );
    const notice = await observeNotice(sandboxes, sandboxes[1]);
    const pausedSince = await observePause(notice);
    const service = await step(
      'start higher service',
      'High service ready on the sandbox host',
      () =>
        until('higher service ready on the sandbox host', 150, async () => {
          const row = await cli('service', 'show', 'probe');
          return (
            row.observed.some(
              (replica) => replica.state === 'ready' && replica.generation === row.generation,
            ) &&
            row.replicaSteps.some((replica) => replica.remotePlacement.nodeId === host) &&
            row
          );
        }),
    );
    const higherReadyAt = now();
    const applied = await applying;
    if (applied.error) {
      throw applied.error;
    }
    checkState(applied.value.complete === true, 'priority service creation did not complete');
    const settled = await cli('service', 'show', 'probe');
    checkState(
      (await cli('work')).running.some(
        (entry) =>
          entry.work.id === service.id && entry.nodeId === host && entry.work.level.id === high,
      ),
      'service did not start at High on the sandbox host',
    );
    checkState(
      (await show(notice.row.id)).state === 'resuming',
      'paused sandbox tried to resume before the service stopped',
    );
    await cli('service', 'stop', service.id, '--version', String(settled.version), '--wait');
    const evidence = await observeResume(notice, pausedSince, higherReadyAt, now());
    notice.victim.boot = evidence.bootAfter;
    return evidence;
  });
  await checked('nothing is paused when that would not make enough room', async () => {
    const [normalSandbox, lowSandbox] = sandboxes;
    await release(normalSandbox.row);
    const protectedSandbox = await fill('equal-High', high);
    // Each sandbox holds one of the two ephemeral CPUs. The challenger can
    // use an empty host, but pausing Low still leaves High occupying a CPU.
    const waiter = await submit(high, 2000);
    const evidence = await waitingWithoutNotice(waiter, [lowSandbox.row, protectedSandbox.row], 35);
    const waiting = (await cli('work')).waiting.find((entry) => entry.work.id === waiter);
    checkState(
      waiting?.reason === 'room' && waiting.work.level.id === high,
      'the High challenger did not report that it was waiting for room',
    );
    await cancelWaiting(waiter);
    await state(waiter, 'cancelled');
    const work = await cli('work');
    checkState(
      !work.waiting.some((entry) => entry.work.id === waiter) &&
        work.running.some(
          (entry) => entry.work.id === lowSandbox.row.id && !entry.priorityInterruption,
        ),
      'the cancelled challenger left a wait or interruption',
    );

    await release(protectedSandbox.row);
    const probe = await submit(low);
    const admitted = await until('released slot accepts new work', 20, async () => {
      const row = await show(probe);
      return ['admitted', 'ready'].includes(row.state) && row;
    });
    const row = admitted.state === 'ready' ? admitted : await state(probe, 'ready');
    await runsOnHost(row);
    const lowRow = await show(lowSandbox.row.id);
    checkState(
      lowRow.state === 'ready' && lowRow.lease.noticeDeadline == null,
      'the Low sandbox received notice after cancellation',
    );
    const bootAfter = await inspect(lowSandbox, lowRow, false);
    return {
      ...evidence,
      reason: waiting.reason,
      bootBefore: lowSandbox.boot,
      bootAfter,
      sameLease: true,
      cancelled: true,
      slotReused: true,
    };
  });
} catch {
  process.exitCode = 1;
} finally {
  following.abort();
  agent?.close();
}
