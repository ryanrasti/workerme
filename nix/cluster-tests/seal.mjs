// What workerd's cluster tests need to run through seal (cluster-test.patch).

import { spawn } from 'node:child_process';
import { createHash, createHmac } from 'node:crypto';
import { createInterface } from 'node:readline';

// The credentials in the tests' configs.
const ID = 'wdtest';
const SECRET = 'wdtest-secret';

// Starts seal in front of the fake S3 on `port`, until this process exits. Answers seal's port.
export async function startSeal(port) {
  const child = spawn('seal', {
    stdio: ['ignore', 'ignore', 'pipe'],
    env: {
      PATH: process.env.PATH,
      SEAL_LISTEN: '127.0.0.1:0',
      AWS_ENDPOINT_URL: `http://127.0.0.1:${port}`,
      AWS_ACCESS_KEY_ID: ID,
      AWS_SECRET_ACCESS_KEY: SECRET,
      SEAL_KEY_0: '07'.repeat(32),
    },
  });
  process.on('exit', () => child.kill());
  const listening = new Promise((resolve, reject) => {
    createInterface({ input: child.stderr }).on('line', (line) => {
      const port = line.match(/^listening on .*:(\d+)$/)?.[1];
      if (port) resolve(Number(port));
      else process.stderr.write(`[seal] ${line}\n`);
    });
    child.on('exit', () => reject(new Error('seal exited')));
  });
  await listening;
  child.stderr.unref();
  child.unref();
  return listening;
}

// `fetch` of `path`, which may have a query, from seal on `port`, signed as a node signs.
export function sealedFetch(port, path, { method = 'GET', headers = {}, body } = {}) {
  const url = new URL(path, `http://127.0.0.1:${port}`);
  const encode = (text) =>
    encodeURIComponent(text).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
  const query = [...url.searchParams].map(([k, v]) => `${encode(k)}=${encode(v)}`).sort().join('&');
  const time = new Date().toISOString().replace(/[-:]|\.\d+/g, '');
  const amz = { 'x-amz-content-sha256': 'UNSIGNED-PAYLOAD', 'x-amz-date': time };
  const signed = Object.entries({ ...amz, host: url.host }).sort();
  const names = signed.map(([name]) => name).join(';');
  const lines = signed.map(([name, value]) => `${name}:${value}\n`).join('');
  const canonical = `${method}\n${url.pathname}\n${query}\n${lines}\n${names}\nUNSIGNED-PAYLOAD`;
  const scope = `${time.slice(0, 8)}/us-east-1/s3/aws4_request`;
  const hash = createHash('sha256').update(canonical).digest('hex');
  const hmac = (key, data) => createHmac('sha256', key).update(data).digest();
  const key = scope.split('/').reduce(hmac, `AWS4${SECRET}`);
  const signature = hmac(key, `AWS4-HMAC-SHA256\n${time}\n${scope}\n${hash}`).toString('hex');
  const authorization = `AWS4-HMAC-SHA256 Credential=${ID}/${scope}, SignedHeaders=${names}, Signature=${signature}`;
  return fetch(url, { method, body, headers: { ...headers, ...amz, authorization } });
}
