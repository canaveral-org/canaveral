import { closeSync, existsSync, fstatSync, openSync, readFileSync, readSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

// Generated values are masked by the workflow. Omit key blocks and encoded
// text here too, and prefix lines so guest text cannot issue commands.
export function safeTail(input, limit = 18) {
  const withoutKeys = input.replaceAll(
    /-----BEGIN [^\r\n-]*PRIVATE KEY-----[\s\S]*?(?:-----END [^\r\n-]*PRIVATE KEY-----|$)/g,
    '[private key omitted]',
  );
  return withoutKeys
    .split(/\r?\n/)
    .filter(Boolean)
    .slice(-limit)
    .map((line) => {
      const plain = line
        .replaceAll(/\x1B\[[0-?]*[ -/]*[@-~]/g, '')
        .replaceAll(/[\x00-\x1F\x7F]/g, ' ');
      // The value beside such a name may be short, so drop the whole line. A
      // problem code or title that only mentions the word stays readable.
      if (
        /(?:password|passphrase|authorization|credential|join[_-]?string|secret|ssh[_ -]?key|user.data|private key|token)s?\\?["']?\s*[:=]|\bbearer\s/i.test(
          plain,
        )
      ) {
        return '| [sensitive line omitted]';
      }
      const redacted = plain.replaceAll(/[A-Za-z0-9+/_=-]{32,}/g, (word) =>
        /^[a-z]+(?:_[a-z]+)+$/.test(word) ? word : '[encoded text omitted]',
      );
      return `| ${redacted.slice(0, 360)}`;
    })
    .join('\n');
}

export function cliRefusal(input, exit) {
  const lines = input.split(/\r?\n/).filter(Boolean);
  let problem;
  for (const line of lines.toReversed()) {
    try {
      const value = JSON.parse(line);
      if (typeof (value?.apiCode ?? value?.code) === 'string') {
        problem = value;
        break;
      }
    } catch {
      // Argument errors from the CLI can be plain text.
    }
  }
  const code = problem?.apiCode ?? problem?.code ?? '';
  const message =
    [problem?.message, problem?.title, lines[0]].find((value) => typeof value === 'string') ?? '';
  const safe = safeTail(message.replaceAll(/\s+/g, ' '), 1).slice(2, 202);
  return `cli_exit=${Number(exit)} problem=${
    /^[a-z][a-z0-9_]{0,80}$/.test(code) ? code : 'none'
  } message=${JSON.stringify(safe)}`;
}

// Only accept the guest agent's fixed diagnostic, never raw serial output.
export function guestProcessLimit(input, mutation) {
  const events =
    /^canaveral-agent process limit (concurrent_commands|unresolved_cleanup|retiring_processes|spawn_would_block|pipe_setup_would_block|workdir_would_block) mutation=([0-9]{1,20}) count=([0-9]{1,10}) limit=([0-9]{1,10})\r?$/gm;
  let last = null;
  for (const [, reason, id, count, limit] of input.matchAll(events)) {
    if (id !== String(mutation)) {
      continue;
    }
    last = {
      reason,
      count: Number(count),
      limit: Number(limit),
      counter: reason.endsWith('_would_block') ? 'tracked_commands' : reason,
    };
  }
  return last;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [mode, exit] = process.argv.slice(2);
  if (mode === '--cli-refusal') {
    console.log(cliRefusal(readFileSync(0, 'utf8'), exit));
  } else {
    for (const path of process.argv.slice(2)) {
      if (
        !existsSync(path) ||
        !/(?:^|\/)(?:qemu|serial|ssh|apt|cloud-init|cluster|registry|daemon|microvm|check|connect|device-listener|returned|pressure|readiness|upgrade|rollback|install-[0-5]|psql-[1-4]|group-[A-M])\.log$/.test(
          path,
        )
      ) {
        continue;
      }
      const fd = openSync(path, 'r');
      try {
        const size = fstatSync(fd).size;
        const buffer = Buffer.alloc(Math.min(size, 24 * 1024));
        readSync(fd, buffer, 0, buffer.length, size - buffer.length);
        console.log(`${path.split('/').slice(-2).join('/')}\n${safeTail(buffer.toString())}`);
      } finally {
        closeSync(fd);
      }
    }
  }
}
