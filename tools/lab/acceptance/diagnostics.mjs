import { closeSync, existsSync, fstatSync, openSync, readSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

// Only accept an allowlisted .log source, and print neither auth-related lines
// nor encoded material. Prefix every line so guest text cannot issue commands.
export function safeTail(input, limit = 18) {
  return input.split(/\r?\n/).slice(-limit - 1).filter(Boolean).map(line => {
    const plain = line.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '').replace(/[\x00-\x1f\x7f]/g, ' ');
    if (/(?:password|passphrase|authorization|credential|joinString|secret|ssh[_ -]?key|user.data|private key|token)/i.test(plain)) {
      return '| [sensitive line omitted]';
    }
    return '| ' + plain.replace(/[A-Za-z0-9+/_=-]{32,}/g, '[encoded text omitted]').slice(0, 360);
  }).join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  for (const path of process.argv.slice(2)) {
    if (!existsSync(path) || !/(?:^|\/)(?:qemu|serial|ssh|apt|cloud-init|cluster|registry|group-(?:[A-H]|promotion))\.log$/.test(path)) continue;
    const fd = openSync(path, 'r');
    try {
      const size = fstatSync(fd).size;
      const buffer = Buffer.alloc(Math.min(size, 24 * 1024));
      readSync(fd, buffer, 0, buffer.length, size - buffer.length);
      console.log(path.split('/').slice(-2).join('/') + '\n' + safeTail(buffer.toString()));
    } finally { closeSync(fd); }
  }
}
