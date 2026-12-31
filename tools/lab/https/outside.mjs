// Everything the HTTPS end-to-end test needs from outside a node: a DNS
// server, an ACME certificate authority that really asks port 80, and an
// image registry. Usage: outside.mjs DIRECTORY ADDRESS REGISTRY_ADDRESS
// [SECONDS OF THE FIRST CERTIFICATE]
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import dgram from 'node:dgram';
import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import path from 'node:path';

const [directory, address, registry, first = '150'] = process.argv.slice(2);
const file = (name) => path.join(directory, name);
const origin = 'https://authority.example.com:14000';
const log = (event) => console.log(JSON.stringify({ at: new Date().toISOString(), ...event }));

// Names the test publishes, as { name: { TXT: [], A: [] } }.
const zone = {
  'authority.example.com': { A: [address] },
  'registry.example.com': { A: [registry] },
};
/** Hostnames whose orders the authority refuses, by problem type. */
const refused = {};

function answerDns(query) {
  const labels = [];
  let at = 12;
  while (query[at] !== 0) {
    labels.push(query.toString('latin1', at + 1, at + 1 + query[at]));
    at += query[at] + 1;
  }
  const question = query.subarray(12, at + 5);
  const type = query.readUInt16BE(at + 1);
  const row = zone[labels.join('.').toLowerCase()];
  const values = { 16: row?.TXT, 1: row?.A }[type] ?? [];
  const head = Buffer.alloc(12);
  query.copy(head, 0, 0, 2);
  head.writeUInt16BE(row ? 0x8580 : 0x8583, 2);
  head.writeUInt16BE(1, 4);
  head.writeUInt16BE(values.length, 6);
  const answers = values.map((value) => {
    const data =
      type === 1
        ? Buffer.from(value.split('.').map(Number))
        : Buffer.concat([Buffer.from([value.length]), Buffer.from(value)]);
    const record = Buffer.alloc(12);
    record.writeUInt16BE(0xc00c, 0);
    record.writeUInt16BE(type, 2);
    record.writeUInt16BE(1, 4);
    record.writeUInt32BE(1, 6);
    record.writeUInt16BE(data.length, 10);
    return Buffer.concat([record, data]);
  });
  return Buffer.concat([head, question, ...answers]);
}

const dns = dgram.createSocket('udp4');
dns.on('message', (query, from) => dns.send(answerDns(query), from.port, from.address));
dns.bind(53, address);

const nonces = new Set();
const accounts = [];
const orders = [];
let issued = 0;

const base64 = (value) => Buffer.from(value).toString('base64url');
const problem = (kind, status = 400) => ({
  status,
  problem: { type: `urn:ietf:params:acme:error:${kind}`, detail: kind },
});

/** Check the nonce, the target and the signature of one ACME request. */
function open(target, body) {
  const { protected: head, payload, signature } = JSON.parse(body);
  const fields = JSON.parse(Buffer.from(head, 'base64url'));
  if (!nonces.delete(fields.nonce)) {
    return problem('badNonce');
  }
  const account = fields.jwk ? undefined : accounts.find((row) => row.url === fields.kid);
  const jwk = fields.jwk ?? account?.jwk;
  if (!jwk) {
    return problem('accountDoesNotExist');
  }
  const key = {
    key: crypto.createPublicKey({ key: jwk, format: 'jwk' }),
    dsaEncoding: 'ieee-p1363',
  };
  const valid =
    fields.url === origin + target &&
    fields.alg === 'ES256' &&
    crypto.verify(
      'sha256',
      Buffer.from(`${head}.${payload}`),
      key,
      Buffer.from(signature, 'base64url'),
    );
  if (!valid) {
    return problem('malformed');
  }
  return {
    account,
    jwk,
    payload: payload ? JSON.parse(Buffer.from(payload, 'base64url')) : undefined,
  };
}

const thumbprint = ({ crv, kty, x, y }) =>
  crypto.createHash('sha256').update(JSON.stringify({ crv, kty, x, y })).digest('base64url');

/** Ask port 80 of the name for the token, as a public authority does. */
async function validate(order) {
  const target = zone[order.name]?.A?.[0];
  if (!target) {
    return 'dns';
  }
  const expected = `${order.token}.${thumbprint(order.account.jwk)}`;
  return new Promise((resolve) => {
    const request = http.get(
      {
        host: target,
        port: 80,
        timeout: 3000,
        agent: false,
        path: `/.well-known/acme-challenge/${order.token}`,
        headers: { host: order.name },
      },
      (response) => {
        let text = '';
        response.on('data', (part) => {
          text += part;
        });
        response.on('end', () =>
          resolve(
            response.statusCode === 200 && text.trim() === expected ? undefined : 'unauthorized',
          ),
        );
      },
    );
    request.on('timeout', () => request.destroy(new Error('timeout')));
    request.on('error', () => resolve('connection'));
  });
}

const stamp = (seconds) =>
  new Date(seconds * 1000).toISOString().replaceAll(/[-:T]/g, '').replace(/\..*/, 'Z');

/** The first certificate can be short, so a test also sees its renewal. */
function sign(name, csr) {
  const now = Math.floor(Date.now() / 1000);
  const life = issued === 0 ? Number(first) : 3600;
  issued += 1;
  const request = file(`request-${issued}.der`);
  const leaf = file(`leaf-${issued}.pem`);
  fs.writeFileSync(request, csr);
  fs.writeFileSync(
    file('leaf.cnf'),
    [
      '[ca]',
      'default_ca=lab',
      '[lab]',
      `new_certs_dir=${directory}`,
      `database=${file('index.txt')}`,
      'rand_serial=yes',
      'default_md=sha256',
      'policy=any',
      'unique_subject=no',
      'x509_extensions=leaf',
      '[any]',
      'commonName=optional',
      '[leaf]',
      `subjectAltName=DNS:${name}`,
      'extendedKeyUsage=serverAuth',
      '',
    ].join('\n'),
  );
  fs.closeSync(fs.openSync(file('index.txt'), 'a'));
  execFileSync(
    'openssl',
    [
      'ca',
      '-batch',
      '-notext',
      '-config',
      file('leaf.cnf'),
      '-cert',
      file('ca.pem'),
      '-keyfile',
      file('ca.key'),
      '-inform',
      'DER',
      '-in',
      request,
      '-subj',
      `/CN=${name}`,
      '-startdate',
      stamp(now - 60),
      '-enddate',
      stamp(now + life),
      '-out',
      leaf,
    ],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  );
  return fs.readFileSync(leaf, 'utf8') + fs.readFileSync(file('ca.pem'), 'utf8');
}

function view(order) {
  const base = `${origin}/order/${order.id}`;
  return {
    status: order.status,
    identifiers: [{ type: 'dns', value: order.name }],
    authorizations: [`${base}/authorization`],
    finalize: `${base}/finalise`,
    ...(order.chain ? { certificate: `${base}/certificate` } : {}),
  };
}

function challenge(order) {
  return {
    type: 'http-01',
    url: `${origin}/order/${order.id}/challenge`,
    token: order.token,
    status: order.validation,
    ...(order.error ? { error: problem(order.error).problem } : {}),
  };
}

async function acme(target, body) {
  const request = open(target, body);
  if (request.problem) {
    return request;
  }
  if (target === '/account') {
    let account = accounts.find((row) => thumbprint(row.jwk) === thumbprint(request.jwk));
    const created = !account;
    if (created) {
      account = { url: `${origin}/account/${accounts.length + 1}`, jwk: request.jwk };
      accounts.push(account);
    }
    return { status: created ? 201 : 200, location: account.url, json: { status: 'valid' } };
  }
  if (!request.account) {
    return problem('unauthorized', 403);
  }
  if (target === '/new-order') {
    const name = request.payload.identifiers[0].value;
    log({ event: 'order', name });
    if (refused[name]) {
      return problem(refused[name], 429);
    }
    const order = {
      id: orders.length + 1,
      name,
      account: request.account,
      status: 'pending',
      validation: 'pending',
      token: base64(crypto.randomBytes(24)),
    };
    orders.push(order);
    return { status: 201, location: `${origin}/order/${order.id}`, json: view(order) };
  }
  const [, id, step] = target.match(/^\/order\/(\d+)(?:\/(\w+))?$/) ?? [];
  const order = orders[Number(id) - 1];
  if (!order || order.account !== request.account) {
    return problem('malformed', 404);
  }
  switch (step) {
    case undefined: {
      return { json: view(order), location: `${origin}/order/${order.id}` };
    }
    case 'authorization': {
      return {
        json: {
          identifier: { type: 'dns', value: order.name },
          status: order.validation,
          challenges: [challenge(order)],
        },
      };
    }
    case 'challenge': {
      if (order.validation === 'pending' && request.payload) {
        const error = await validate(order);
        order.error = error;
        order.validation = error ? 'invalid' : 'valid';
        order.status = error ? 'invalid' : 'ready';
        log({ event: 'validation', name: order.name, result: error ?? 'valid' });
      }
      return { json: challenge(order) };
    }
    case 'finalise': {
      if (order.status !== 'ready') {
        return problem('orderNotReady', 403);
      }
      order.chain = sign(order.name, Buffer.from(request.payload.csr, 'base64url'));
      order.status = 'valid';
      log({ event: 'issued', name: order.name });
      return { json: view(order), location: `${origin}/order/${order.id}` };
    }
    case 'certificate': {
      return { text: order.chain };
    }
    default: {
      return problem('malformed', 404);
    }
  }
}

const read = async (request) => {
  const parts = [];
  for await (const part of request) {
    parts.push(part);
  }
  return Buffer.concat(parts).toString();
};

const tls = (name) => ({
  cert: fs.readFileSync(file(`${name}.pem`)),
  key: fs.readFileSync(file(`${name}.key`)),
});

https
  .createServer(tls('authority'), async (request, response) => {
    const nonce = base64(crypto.randomBytes(16));
    nonces.add(nonce);
    response.setHeader('Replay-Nonce', nonce);
    try {
      if (request.url === '/directory') {
        response.end(
          JSON.stringify({
            newNonce: `${origin}/nonce`,
            newAccount: `${origin}/account`,
            newOrder: `${origin}/new-order`,
          }),
        );
      } else if (request.url === '/nonce') {
        response.end();
      } else {
        const reply = await acme(request.url, await read(request));
        if (reply.location) {
          response.setHeader('Location', reply.location);
        }
        response.statusCode = reply.status ?? 200;
        response.setHeader(
          'Content-Type',
          reply.problem ? 'application/problem+json' : 'application/json',
        );
        response.end(reply.text ?? JSON.stringify(reply.problem ?? reply.json));
      }
    } catch (error) {
      log({ event: 'error', url: request.url, error: String(error.stderr ?? error.stack) });
      response.statusCode = 500;
      response.end(JSON.stringify(problem('serverInternal').problem));
    }
  })
  .listen(14_000, address);

const blobs = JSON.parse(fs.readFileSync(file('image.json')));
https
  .createServer(tls('registry'), (request, response) => {
    const digest = request.url.split('/').at(-1);
    const blob = blobs[digest];
    if (request.url === '/v2/') {
      return response.end('{}');
    }
    if (!blob) {
      response.statusCode = 404;
      return response.end('{}');
    }
    const bytes = fs.readFileSync(file(blob.file));
    response.setHeader('Content-Type', blob.type);
    response.setHeader('Content-Length', bytes.length);
    response.setHeader('Docker-Content-Digest', digest);
    return response.end(request.method === 'HEAD' ? undefined : bytes);
  })
  .listen(5000, registry);

// The test changes the outside world here.
http
  .createServer(async (request, response) => {
    const change = JSON.parse(await read(request));
    if (request.url === '/dns') {
      for (const [name, row] of Object.entries(change)) {
        zone[name] = { ...zone[name], ...row };
      }
    }
    if (request.url === '/refuse') {
      Object.assign(refused, change);
    }
    log({ event: 'change', url: request.url, change });
    response.end();
  })
  .listen(9000, '127.0.0.1', () => log({ event: 'ready' }));
