import { appendFileSync, readFileSync } from 'node:fs';
import { get } from 'node:https';
import { isIPv4 } from 'node:net';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { summary } from '../https/visits.mjs';

function page(host, hostname, ca) {
  return new Promise(resolve => {
    const request = get({
      host, servername: hostname, headers: {host: hostname}, path: '/cgi-bin/page',
      ca, agent: false, signal: AbortSignal.timeout(2000),
    }, response => {
      let body = '';
      response.setEncoding('utf8');
      response.on('data', chunk => {
        body += chunk;
        if (body.length > 128) response.destroy();
      });
      response.on('error', () => resolve(false));
      response.on('close', () => resolve(false));
      response.on('end', () => resolve(response.statusCode === 200 && body === 'api-online\n'));
    });
    request.on('error', () => resolve(false));
  });
}

async function watch(path, ca, hostname, addresses) {
  if (new Set(addresses).size !== 3 || !addresses.every(isIPv4)) throw Error('expected three lab IPv4 addresses');
  async function visit(visitor, hosts) {
    const at = Date.now();
    let answeredBy = null;
    for (const host of hosts) {
      if (await page(host, hostname, ca)) {
        answeredBy = host;
        break;
      }
    }
    const row = {visitor, at, ms: Date.now() - at, ok: answeredBy !== null, answeredBy, errors: ['no HTTPS page']};
    appendFileSync(path, JSON.stringify(row) + '\n', {mode: 0o600});
  }
  const tick = () => {
    void visit('any', addresses);
    for (const host of addresses) void visit(host, [host]);
  };
  tick();
  setInterval(tick, 200);
}

function windowed(visits, visitors, from, to) {
  const window = summary(visits, from, to);
  return Object.fromEntries(visitors.map(visitor =>
    [visitor, window[visitor] ?? {requests: 0, failed: 0, longestGapMs: to - from}]));
}

function answering(visitors, from, to) {
  return Object.values(visitors).every(({requests, failed, longestGapMs}) =>
    requests * 1000 >= 4 * (to - from) && failed * 5 < requests && longestGapMs < 10_000);
}

// The addresses that stayed up, while the lost host boots and joins again.
export function returnEvidence(visits, addresses, lost, from, to) {
  const visitors = windowed(visits, ['any', ...addresses.filter(address => address !== lost)], from, to);
  return {passed: answering(visitors, from, to), visitors};
}

// The power goes off between `from` and `cut`. A request in that time counts for
// the addresses that stay up. The lost one has to be silent from `cut`.
export function lossEvidence(visits, addresses, lost, from, cut, to) {
  const surviving = addresses.filter(address => address !== lost);
  const visitors = windowed(visits, ['any', ...surviving], from, to);
  // The app has settled when nothing fails in the last 30 seconds.
  const settled = Object.values(windowed(visits, ['any', ...surviving], to - 30_000, to));
  const healthy = answering(visitors, from, to) && settled.every(({requests, failed}) => requests > 0 && failed === 0);
  const answers = visits.filter(visit => visit.visitor === 'any' && visit.ok &&
    visit.at >= cut && visit.at + visit.ms < to);
  const alternateMs = answers.length ? Math.min(...answers.map(visit => visit.at + visit.ms)) - from : null;
  const dark = windowed(visits, [lost], cut, to)[lost];
  return {passed: from <= cut && to - cut >= 130_000 && surviving.length === 2 && healthy &&
    dark.requests > 0 && dark.failed === dark.requests &&
    alternateMs !== null && alternateMs < 10_000 &&
    answers.every(visit => surviving.includes(visit.answeredBy)), alternateMs,
    visitors: {...visitors, [lost]: dark}};
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [mode, path, ...args] = process.argv.slice(2);
  if (mode === 'watch') {
    const [ca, hostname, ...addresses] = args;
    await watch(path, readFileSync(ca), hostname, addresses);
  } else if (mode === 'loss' || mode === 'return') {
    const times = args.splice(1, mode === 'loss' ? 3 : 2).map(Number);
    const [lost, ...addresses] = args;
    const visits = readFileSync(path, 'utf8').split('\n').slice(0, -1).map(line => JSON.parse(line));
    const evidence = mode === 'loss' ? lossEvidence : returnEvidence;
    const result = evidence(visits, addresses, lost, ...times);
    console.log(JSON.stringify(result));
    if (!result.passed) process.exitCode = 1;
  } else {
    process.exitCode = 2;
  }
}
