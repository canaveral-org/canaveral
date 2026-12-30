import { closeSync, existsSync, fstatSync, openSync, readSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

// Generated values are masked by the workflow. Omit key blocks and encoded
// text here too, and prefix lines so guest text cannot issue commands.
export function safeTail(input, limit = 18) {
  const withoutKeys = input.replace(/-----BEGIN [^\r\n-]*PRIVATE KEY-----[\s\S]*?(?:-----END [^\r\n-]*PRIVATE KEY-----|$)/g, '[private key omitted]');
  return withoutKeys.split(/\r?\n/).filter(Boolean).slice(-limit).map(line => {
    const plain = line.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '').replace(/[\x00-\x1f\x7f]/g, ' ');
    // The value beside such a name may be short, so drop the whole line. A
    // problem code or title that only mentions the word stays readable.
    if (/(?:password|passphrase|authorization|credential|join[_-]?string|secret|ssh[_ -]?key|user.data|private key|token)s?\\?["']?\s*[:=]|\bbearer\s/i.test(plain)) return '| [sensitive line omitted]';
    const redacted = plain.replace(/[A-Za-z0-9+/_=-]{32,}/g, word =>
      /^[a-z]+(?:_[a-z]+)+$/.test(word) ? word : '[encoded text omitted]');
    return '| ' + redacted.slice(0, 360);
  }).join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  for (const path of process.argv.slice(2)) {
    if (!existsSync(path) || !/(?:^|\/)(?:qemu|serial|ssh|apt|cloud-init|cluster|registry|daemon|check|connect|device-listener|returned|pressure|readiness|upgrade|rollback|install-[0-5]|psql-[1-4]|group-[A-J])\.log$/.test(path)) continue;
    const fd = openSync(path, 'r');
    try {
      const size = fstatSync(fd).size;
      const buffer = Buffer.alloc(Math.min(size, 24 * 1024));
      readSync(fd, buffer, 0, buffer.length, size - buffer.length);
      console.log(path.split('/').slice(-2).join('/') + '\n' + safeTail(buffer.toString()));
    } finally { closeSync(fd); }
  }
}
