// Cloudflare OS on two nodes, a and b, with one bucket and a seal for each node. See test.nix.

import assert from 'node:assert/strict';
import { type ChildProcess, execFileSync, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { mkdirSync, openSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { Readable } from 'node:stream';
import { setTimeout as sleep } from 'node:timers/promises';
import { gunzipSync } from 'node:zlib';
import { newWebSocketRpcSession } from './capnweb/dist/index.js';
import playwright, { type BrowserContext, type Page } from './playwright/index.js';

type Session = Awaited<ReturnType<BrowserContext['storageState']>>;

const [built, chromiumPath] = process.argv.slice(2);
const dir = process.cwd();
const app = join(dir, 'app');
const store = join(dir, 'store');
const json = JSON.stringify;
const secret = () => randomBytes(32).toString('hex');
const s3 = { AWS_REGION: 'us-east-1', AWS_ACCESS_KEY_ID: 'test', AWS_SECRET_ACCESS_KEY: secret() };
const sealKey = secret();
const clusterKey = secret();

async function until(what: string, seconds: number, ready: () => Promise<unknown>) {
  const end = Date.now() + seconds * 1000;
  while (Date.now() < end) {
    if (await ready().catch(() => false)) return;
    await sleep(100);
  }
  throw new Error(`${what}: not within ${seconds} s`);
}

function start(name: string, command: string, args: string[], env: NodeJS.ProcessEnv) {
  const log = openSync(join(dir, `${name}.log`), 'a');
  const { PATH, SSL_CERT_FILE } = process.env;
  return spawn(command, args, { cwd: app, stdio: ['ignore', log, log], env: { PATH, SSL_CERT_FILE, ...env } });
}

// The app, whose Workers may also reach this machine, for the model.
function makeApp() {
  mkdirSync(app);
  for (const name of ['assets', 'modules']) symlinkSync(join(built, name), join(app, name));
  const internet = '(name = "internet", network = (allow = ["public", "private"])),';
  const config = readFileSync(join(built, 'config.capnp'), 'utf8').replace('services = [', `services = [${internet}`);
  writeFileSync(join(app, 'config.capnp'), config);
}

async function startStore() {
  mkdirSync(join(store, 'test'), { recursive: true });
  mkdirSync(join(dir, 'meta'));
  start('store', 'versitygw', ['--port', '127.0.0.1:7070', 'posix', '--sidecar', join(dir, 'meta'), store], {
    ROOT_ACCESS_KEY: s3.AWS_ACCESS_KEY_ID,
    ROOT_SECRET_KEY: s3.AWS_SECRET_ACCESS_KEY,
  });
  await until('the store', 10, async () => (await fetch('http://127.0.0.1:7070')).status);
}

class Node {
  readonly name: string;
  readonly disk: string;
  readonly http: string;
  readonly cluster: string;
  readonly seal: string;
  private sealed = false;
  private process?: ChildProcess;

  constructor(name: string, number: number) {
    this.name = name;
    this.disk = join(dir, name);
    this.http = `127.0.0.1:${8080 + number}`;
    this.cluster = `127.0.0.1:${7000 + number}`;
    this.seal = `127.0.0.1:${9000 + number}`;
  }

  async start() {
    if (!this.sealed) {
      this.sealed = true;
      start(`seal-${this.name}`, 'seal', [], {
        ...s3,
        AWS_ENDPOINT_URL: 'http://127.0.0.1:7070',
        SEAL_KEY_0: sealKey,
        SEAL_LISTEN: this.seal,
      });
      await until('seal', 10, async () => (await fetch(`http://${this.seal}`)).status);
    }
    mkdirSync(this.disk, { recursive: true });
    const args = ['serve', 'config.capnp', '--experimental', `--directory-path=do-storage=${this.disk}`];
    args.push(`--cluster-addr=${this.cluster}`, `--socket-addr=http=${this.http}`);
    this.process = start(this.name, 'workerd', args, {
      ...s3,
      AWS_ENDPOINT_URL: `http://${this.seal}`,
      WORKERD_CLUSTER_BUCKET: 's3://test/cluster',
      WORKERD_CLUSTER_KEY: clusterKey,
    });
    await until(`node ${this.name}`, 60, async () => (await fetch(`http://${this.cluster}/ready`)).ok);
  }

  async stop(signal: NodeJS.Signals) {
    const stopped = once(this.process!, 'exit');
    this.process!.kill(signal);
    await stopped;
  }

  // A page for which the app's address leads to this node, as DNS could.
  async page(storageState?: Session) {
    const browser = await playwright.chromium.launch({
      executablePath: chromiumPath,
      args: [`--host-resolver-rules=MAP os.localhost:80 ${this.http}`],
    });
    return (await browser.newContext({ storageState })).newPage();
  }
}

// The objects in the bucket, by key.
const keys = () =>
  readdirSync(join(store, 'test'), { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => join(entry.parentPath, entry.name).slice(store.length + 1));

// An object's contents, decrypted by seal.
const unsealed = (key: string) =>
  execFileSync('curl', [
    ...['--silent', '--fail', '--user', `${s3.AWS_ACCESS_KEY_ID}:${s3.AWS_SECRET_ACCESS_KEY}`],
    ...['--aws-sigv4', `aws:amz:${s3.AWS_REGION}:s3`, `http://${a.seal}/${key}`],
  ]);

// workerd compresses what it stores.
const contents = (bytes: Buffer) => (bytes.subarray(0, 2).toString('hex') === '1f8b' ? gunzipSync(bytes) : bytes);

// The node that runs a Durable Object, by workerd's records in the bucket.
function runningOn(object: string) {
  const read = (end: string) => unsealed(keys().find((key) => key.endsWith(end))!).toString();
  const { node } = JSON.parse(read(`/${object}/leader.json`));
  const record = read(`/nodes/${node}.json`);
  return [a, b].find(({ cluster }) => record.includes(cluster));
}

async function signUp(page: Page) {
  const password = secret();
  await page.goto('http://os.localhost/signup');
  await page.getByLabel('Username').fill('tester');
  await page.getByLabel('Password', { exact: true }).fill(password);
  await page.getByLabel('Confirm Password').fill(password);
  await page.getByRole('button', { name: 'Create account' }).click();
  await page.getByPlaceholder('How should we call you?').fill('Tester');
  const next = page.getByRole('button', { name: 'Next', exact: true });
  const done = page.getByRole('button', { name: "Let's build" });
  await until('the end of the questions', 30, async () => {
    if (await done.isVisible()) return true;
    await next.click({ timeout: 1000 });
  });
  await done.click();
  await page.getByText('What are we working on?').waitFor();
}

// Makes a document. Answers the path of its workspace.
async function makeDocument(page: Page) {
  await page.goto('http://os.localhost/blueprint/format.document');
  await page.getByRole('button', { name: 'Create Gadget' }).click();
  await page.waitForURL('**/workspace/*');
  return new URL(page.url()).pathname;
}

// The document is in a frame of the page.
const editor = (page: Page) => page.frameLocator('iframe').locator('[contenteditable=true]').first();

async function type(page: Page, text: string) {
  await editor(page).click();
  await page.keyboard.press('Control+End');
  await page.keyboard.type(text);
}

async function shows(page: Page, text: string, seconds = 30) {
  const what = `"${text}" on ${page.url()}`;
  await until(what, seconds, async () => (await editor(page).innerText({ timeout: 1000 })).trim() === text);
}

// Opens the workspace again and again until the document has this text. Answers how long since `from`,
// or since now.
async function reopen(page: Page, workspace: string, text: string, from = Date.now()) {
  await until(`the document "${text}"`, 90, async () => {
    await page.goto(`http://os.localhost${workspace}`, { timeout: 5000 });
    return shows(page, text, 5).then(() => true);
  });
  return `${((Date.now() - from) / 1000).toFixed(1)} s`;
}

// The parts of the app's API that are used here.
interface PublicApi {
  authenticate(token: string): Api;
}
interface Api {
  addModel(profile: object, config: object): void;
  newWorkspace(): Workspace;
}
interface Workspace {
  newChat(message: string, model: string, mode: string): number;
}

// An answer of OpenAI's API, as a stream.
function completion(delta: object, finish_reason: string) {
  const base = { id: 'fake', object: 'chat.completion.chunk', created: 0, model: 'fake' };
  const chunks = [
    { ...base, choices: [{ index: 0, delta: { role: 'assistant', ...delta }, finish_reason: null }] },
    { ...base, choices: [{ index: 0, delta: {}, finish_reason }] },
  ];
  return [...chunks.map((chunk) => JSON.stringify(chunk)), '[DONE]'].map((data) => `data: ${data}\n\n`).join('');
}

// Has an agent run code, as the model here tells it to, and answers what the code printed.
async function runAgent(node: Node, token: string) {
  const code = 'export default async function () { console.log(`6 times 7 is ${6 * 7}`); }';
  const call = { index: 0, id: 'run', type: 'function', function: { name: 'executeCode', arguments: json({ code }) } };
  let printed: string | undefined;
  const model = createServer(async (request, response) => {
    const { messages } = (await new Response(Readable.toWeb(request) as ReadableStream).json()) as {
      messages: { role: string; content: unknown }[];
    };
    const result = messages.find(({ role }) => role === 'tool');
    if (result) printed = json(result.content);
    // Requests for a title have one message, and the agent's more.
    const run = messages.length > 1 && !result;
    response.writeHead(200, { 'content-type': 'text/event-stream' });
    response.end(run ? completion({ tool_calls: [call] }, 'tool_calls') : completion({ content: 'Done' }, 'stop'));
  }).listen(11434, '127.0.0.1');

  const api = newWebSocketRpcSession<PublicApi>(`ws://${node.http}/api`).authenticate(token);
  const config = { provider: 'ollama', model: 'fake', apiUrl: 'http://127.0.0.1:11434', apiToken: '' };
  await api.addModel({ type: 'agent', id: 'fake', name: 'Fake' }, config);
  await api.newWorkspace().newChat('What is 6 times 7?', 'fake', 'auto');
  await until("the agent's code", 30, async () => printed);
  model.close();
  return printed!;
}

const a = new Node('a', 1);
const b = new Node('b', 2);

async function test() {
  makeApp();
  await startStore();
  await a.start();

  let onA = await a.page();
  await signUp(onA);
  const workspace = await makeDocument(onA);
  // Unlikely to be in the store by chance.
  const marker = `marker-${secret()}`;
  let text = marker;
  await type(onA, text);
  await shows(onA, text);
  // The app keeps the ids of workspaces, by the names that their addresses have.
  const ids = await onA.evaluate<string>("localStorage['workshop-app:workspace-url-ids']");
  const [object] = Object.values<string>(JSON.parse(ids));
  // For new browsers that are already signed in.
  const session = await onA.context().storageState();
  let from = Date.now();
  await a.stop('SIGTERM');
  await a.start();
  onA = await a.page(session);
  console.log(`ok: ${await reopen(onA, workspace, text, from)} after a, alone, began to restart, the document is back`);

  await b.start();
  let onB = await b.page(session);
  await reopen(onB, workspace, text);
  console.log('ok: a document made on a opens on b, signed in');

  await type(onB, ' from-b');
  await shows(onA, (text += ' from-b'));
  await type(onA, ' from-a');
  await shows(onB, (text += ' from-a'));
  console.log('ok: each node shows the edits made on the other');

  // From here, each check opens a new page. One that was open has to be reloaded if its first try to
  // sign in again fails, as Cloudflare OS doesn't try twice.
  assert.equal(runningOn(object), a);
  from = Date.now();
  await a.stop('SIGTERM');
  onB = await b.page(session);
  console.log(`ok: ${await reopen(onB, workspace, text, from)} after a began to stop, the document is on b`);
  await type(onB, ' without-a');
  await a.start();
  await reopen(onA, workspace, (text += ' without-a'));

  assert.equal(runningOn(object), b);
  from = Date.now();
  await b.stop('SIGKILL');
  onA = await a.page(session);
  console.log(`ok: ${await reopen(onA, workspace, text, from)} after b was killed, the document is on a`);
  await type(onA, ' without-b');
  await b.start();
  onB = await b.page(session);
  await reopen(onB, workspace, (text += ' without-b'));

  await Promise.all([a.stop('SIGTERM'), b.stop('SIGTERM')]);
  rmSync(a.disk, { recursive: true });
  rmSync(b.disk, { recursive: true });
  await Promise.all([a.start(), b.start()]);
  onB = await b.page(session);
  console.log(`ok: with new disks, the document is back in ${await reopen(onB, workspace, text)}`);

  const inStore = keys().filter((key) => contents(readFileSync(join(store, key))).includes(marker));
  const throughSeal = keys().filter((key) => contents(unsealed(key)).includes(marker));
  assert.deepEqual(inStore, []);
  assert.notDeepEqual(throughSeal, []);
  console.log('ok: the text is not in the store, but it is there through seal');

  const token = await onB.evaluate<string>("localStorage['authToken']");
  assert.match(await runAgent(b, token), /6 times 7 is 42/);
  console.log('ok: an agent ran code');
}

try {
  await Promise.race([
    test(),
    sleep(300_000).then(() => {
      throw new Error('the test took more than 5 minutes');
    }),
  ]);
  process.exit();
} catch (error) {
  for (const log of readdirSync(dir).filter((name) => name.endsWith('.log'))) {
    console.error(`${log}:\n${readFileSync(join(dir, log), 'utf8').slice(-3000)}`);
  }
  console.error(error);
  process.exit(1);
}
