import { createReadStream, readFileSync, statSync } from 'node:fs';
import { createServer } from 'node:https';
import { join } from 'node:path';

const [, , directory, address] = process.argv;
const read = (file) => readFileSync(join(directory, file));
const images = JSON.parse(read('release-images.json'));
const digestPattern = /^sha256:[a-f0-9]{64}$/;
const reply = (response, status) => response.writeHead(status).end();

// This isolated fixture lets the runner move one tag while both digests remain served.
createServer({ key: read('registry.key'), cert: read('registry.pem') }, (request, response) => {
  if (request.method !== 'GET' && request.method !== 'HEAD') {
    return reply(response, 405);
  }
  response.setHeader('Docker-Distribution-API-Version', 'registry/2.0');
  if (request.url === '/v2/') {
    return reply(response, 200);
  }
  const match = /^\/v2\/lab\/releases\/(manifests|blobs)\/([^/]+)$/.exec(request.url);
  if (!match) {
    return reply(response, 404);
  }
  const [, kind, reference] = match;
  const digest =
    kind === 'manifests' && reference === 'release'
      ? read('release-tag').toString('utf8').trim()
      : reference;
  const image = digestPattern.test(digest) && images[digest];
  if (
    !image ||
    (kind === 'manifests') !== (image.type === 'application/vnd.oci.image.manifest.v1+json')
  ) {
    return reply(response, 404);
  }
  const file = join(directory, image.file);
  response.writeHead(200, {
    'Content-Type': image.type,
    'Content-Length': statSync(file).size,
    'Docker-Content-Digest': digest,
  });
  if (request.method === 'HEAD') {
    return response.end();
  }
  const stream = createReadStream(file);
  stream.on('error', () => response.destroy());
  stream.pipe(response);
}).listen(5001, address);
