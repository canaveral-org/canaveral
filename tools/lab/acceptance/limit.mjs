import { connect } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';

const [port, limit] = process.argv.slice(2).map(Number);
function socket() {
  const stream = connect(port, '127.0.0.1');
  stream.on('error', () => {});
  return stream;
}
async function status() {
  const stream = socket();
  try {
    return await Promise.race([
      new Promise((resolve) => {
        stream.on('data', (bytes) =>
          resolve(Number(bytes.toString().match(/^HTTP\/1\.1 (\d+)/)?.[1] ?? 0)),
        );
        stream.on('close', () => resolve(0));
        stream.write('GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n');
      }),
      delay(1500, 0),
    ]);
  } finally {
    stream.destroy();
  }
}
const holds = [];
try {
  for (let count = 0; count < limit - 1; count += 1) {
    holds.push(socket());
  }
  await delay(350);
  const below = await status();
  holds.push(socket());
  await delay(350);
  const at = await status();
  if (below === 0 || below === 429 || at !== 429) {
    process.exitCode = 1;
  } else {
    console.log(`effective_connections=${limit}`);
  }
} finally {
  for (const stream of holds) {
    stream.destroy();
  }
}
