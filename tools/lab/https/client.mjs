// A visitor of the HTTPS end-to-end test. Usage:
// client.mjs page|redirect|closed|traffic|hold CA ADDRESS HOSTNAME [FILE]
// client.mjs visitors CA ADDRESS,ADDRESS HOSTNAME FILE
// client.mjs report CA ADDRESS,ADDRESS HOSTNAME FILE FROM TO
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import { setTimeout as sleep } from 'node:timers/promises';
import tls from 'node:tls';

import { summary } from './visits.mjs';

const [command, caFile, address, hostname, output, from, to] = process.argv.slice(2);
const ca = fs.readFileSync(caFile);
const options = (path, more = {}) => ({
  host: address,
  port: 443,
  path,
  ca,
  servername: hostname,
  agent: false,
  ...more,
  headers: { host: hostname, ...more.headers },
});

function request(path, more, send = (stream) => stream.end()) {
  return new Promise((resolve, reject) => {
    const stream = https.request(options(path, more), (response) => {
      const serial = response.socket.getPeerCertificate().serialNumber;
      const hash = crypto.createHash('sha256');
      const parts = [];
      let size = 0;
      response.on('data', (part) => {
        size += part.length;
        hash.update(part);
        if (size < 65_536) {
          parts.push(part);
        }
      });
      response.on('error', reject);
      response.on('end', () =>
        resolve({
          status: response.statusCode,
          serial,
          size,
          sha256: hash.digest('hex'),
          text: Buffer.concat(parts).toString(),
        }),
      );
    });
    stream.on('error', (error) => reject(new Error(`${path}: ${error.message}`)));
    send(stream);
  });
}

/** The byte pattern that the service sends and expects. */
const BLOCK = Buffer.from(Array.from({ length: 251 * 256 }, (_, index) => index % 251));
function* pattern(size) {
  for (let left = size; left > 0; left -= BLOCK.length) {
    yield BLOCK.subarray(0, Math.min(left, BLOCK.length));
  }
}
function patternHash(size) {
  const hash = crypto.createHash('sha256');
  for (const part of pattern(size)) {
    hash.update(part);
  }
  return hash.digest('hex');
}

function websocket() {
  return new Promise((resolve, reject) => {
    const key = crypto.randomBytes(16).toString('base64');
    const stream = https.request(
      options('/ws', {
        headers: {
          connection: 'Upgrade',
          upgrade: 'websocket',
          'sec-websocket-version': '13',
          'sec-websocket-key': key,
        },
      }),
    );
    stream.on('error', reject);
    stream.on('response', (response) => reject(new Error(`no upgrade: ${response.statusCode}`)));
    stream.on('upgrade', (response, socket) => {
      const accept = crypto
        .createHash('sha1')
        .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
        .digest('base64');
      assert.equal(response.headers['sec-websocket-accept'], accept);
      socket.on('error', () => {});
      resolve(socket);
    });
    stream.end();
  });
}

async function say(socket, message) {
  const mask = crypto.randomBytes(4);
  const text = Buffer.from(message);
  const reply = new Promise((resolve, reject) => {
    const gone = () => reject(new Error('the WebSocket closed'));
    socket.once('close', gone);
    socket.once('data', (data) => {
      socket.off('close', gone);
      resolve(data);
    });
  });
  socket.write(
    Buffer.concat([
      Buffer.from([0x81, 0x80 | text.length]),
      mask,
      text.map((byte, at) => byte ^ mask[at % 4]),
    ]),
  );
  assert.equal((await reply).subarray(2).toString(), message);
}

const open = () =>
  new Promise((resolve, reject) => {
    const socket = tls.connect({ host: address, port: 443, ca, servername: hostname }, () =>
      resolve(socket),
    );
    socket.on('error', reject);
  });

const commands = {
  async page() {
    const { status, serial, text } = await request('/page?x=1');
    console.log(JSON.stringify({ status, serial, body: status === 200 ? JSON.parse(text) : text }));
  },

  async redirect() {
    const response = await new Promise((resolve, reject) => {
      http
        .get({ host: address, port: 80, path: '/a?b=1', headers: { host: hostname } }, resolve)
        .on('error', reject);
    });
    console.log(
      JSON.stringify({ status: response.statusCode, location: response.headers.location }),
    );
    response.destroy();
  },

  async closed() {
    const result = await new Promise((resolve) => {
      const socket = net.connect({ host: address, port: 443, timeout: 3000 }, () =>
        resolve('open'),
      );
      socket.on('timeout', () => resolve('timeout'));
      socket.on('error', (error) => resolve(error.code));
    });
    assert.notEqual(result, 'open');
    process.exit(0);
  },

  async traffic() {
    const size = 64 * 1024 * 1024;
    // Slow clients: one says nothing after the handshake, one sends its
    // headers a byte at a time and one never reads its download.
    const silent = await open();
    const trickle = await open();
    const trickled = new Promise((resolve) => trickle.on('close', resolve));
    trickle.on('error', () => {});
    const drip = setInterval(() => trickle.writable && trickle.write('G'), 1000);
    const stalled = await open();
    stalled.pause();
    stalled.write(`GET /download?bytes=${size} HTTP/1.1\r\nhost: ${hostname}\r\n\r\n`);

    const socket = await websocket();
    const many = [];
    for (let index = 0; index < 150; index += 1) {
      many.push(request('/page'));
    }
    const pages = await Promise.all(many);
    assert.deepEqual([...new Set(pages.map((page) => page.status))], [200]);
    const replicas = new Set(pages.map((page) => JSON.parse(page.text).replica));

    const started = Date.now();
    const [upload, download] = await Promise.all([
      request('/upload', { method: 'POST' }, async (stream) => {
        for (const part of pattern(size)) {
          if (!stream.write(part)) {
            await new Promise((done) => stream.once('drain', done));
          }
        }
        stream.end();
      }),
      request(`/download?bytes=${size}`),
      (async () => {
        for (let index = 0; index < 20; index += 1) {
          await say(socket, `message ${index}`);
        }
      })(),
    ]);
    const expected = patternHash(size);
    assert.deepEqual(JSON.parse(upload.text), { size, sha256: expected });
    assert.deepEqual([download.size, download.sha256], [size, expected]);
    await say(socket, 'still here');
    await Promise.race([
      trickled,
      sleep(20_000).then(() => assert.fail('a slow header kept its connection')),
    ]);
    clearInterval(drip);
    for (const other of [silent, stalled, socket]) {
      other.destroy();
    }
    console.log(
      JSON.stringify({ replicas: replicas.size, transferSeconds: (Date.now() - started) / 1000 }),
    );
    process.exit(0);
  },

  // Keep one WebSocket busy until the other side closes it.
  async hold() {
    const socket = await websocket();
    let closed = false;
    let slowest = 0;
    // The reader never sees half a line. Only the reply is timed, not the disk.
    const report = (line) => {
      fs.writeFileSync(`${output}.new`, `${line}\n`);
      fs.renameSync(`${output}.new`, output);
    };
    socket.on('close', () => {
      closed = true;
    });
    // oxlint-disable-next-line no-unmodified-loop-condition -- the socket's close handler sets it
    for (let count = 1; !closed; count += 1) {
      const sent = performance.now();
      try {
        await say(socket, `hold ${count}`);
      } catch {
        break;
      }
      slowest = Math.max(slowest, Math.round(performance.now() - sent));
      report(`${count} ${slowest}`);
      await sleep(250);
    }
    report('closed');
    process.exit(0);
  },

  // Keep asking until somebody stops this: one visitor per address, who asks
  // only there, and one who tries the next address after two seconds, as a
  // browser does with a name that has several. Every page asks a second
  // service of the app. One line per visit: when it started, how long it
  // took, and who answered.
  async visitors() {
    const addresses = address.split(',');
    const file = fs.createWriteStream(output);
    const ask = async (host) => {
      const { status, text } = await request('/api', { host, signal: AbortSignal.timeout(2000) });
      assert.equal(status, 200, `status ${status}: ${text}`);
      return JSON.parse(text);
    };
    const visit = async (visitor, hosts) => {
      const at = Date.now();
      const errors = [];
      for (const host of hosts) {
        try {
          const { replica, api } = await ask(host);
          return file.write(
            `${JSON.stringify({ visitor, at, ms: Date.now() - at, ok: true, replica, api })}\n`,
          );
        } catch (error) {
          errors.push(`${host} ${error.message}`);
        }
      }
      return file.write(
        `${JSON.stringify({ visitor, at, ms: Date.now() - at, ok: false, errors })}\n`,
      );
    };
    for (;;) {
      visit('any', addresses);
      for (const host of addresses) {
        visit(host, [host]);
      }
      await sleep(250);
    }
  },

  async report() {
    const lines = fs.readFileSync(output, 'utf8').split('\n').slice(0, -1);
    console.log(
      JSON.stringify(
        summary(
          lines.map((line) => JSON.parse(line)),
          Number(from),
          Number(to),
        ),
      ),
    );
  },
};
await commands[command]();
