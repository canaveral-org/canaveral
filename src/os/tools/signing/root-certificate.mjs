// Prints the certificate of the boot root, which only the files for the firmware
// still hold once the offline folder is gone:
//
//   node root-certificate.mjs image/efi/loader/keys/auto/db.auth
//
// The layout is the one that firmware-keys.mjs writes.
import { X509Certificate } from 'node:crypto';
import { readFileSync } from 'node:fs';

const file = readFileSync(process.argv[2]);
const content = file.subarray(16 + file.readUInt32LE(16));
if (content.readUInt32LE(16) !== content.length) {
  throw new Error('This file does not hold exactly one certificate');
}
process.stdout.write(new X509Certificate(content.subarray(44)).toString());
