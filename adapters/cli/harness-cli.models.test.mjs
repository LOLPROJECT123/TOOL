// `models`, `models load` and `models unload` as they are run, against a
// stand-in gateway on this computer.

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import http from 'node:http';
import { afterEach, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { parseModelsArgs } from './harness-cli.mjs';

const CLI = fileURLToPath(new URL('./harness-cli.mjs', import.meta.url));
const servers = [];

const value = (v, source = 'reported') => ({ value: v, source: v === null ? 'unknown' : source });

function entry(provider, model_id, more = {}) {
  return {
    provider,
    model_id,
    hosted: false,
    aka: [],
    name: model_id,
    device: 'This computer',
    disk_gb: value(null),
    declared_ctx: value(null),
    loaded_ctx: value(null),
    loaded: value(null),
    ...more,
  };
}

/**
 * A stand-in gateway. `views` are the answers of the loads route in order, the
 * last one repeating. `asked` is how the load or unload itself is answered;
 * `null` closes the connection without an answer.
 */
async function gateway({ entries = [], notes = [], views = [], asked = [202, { accepted: true }] } = {}) {
  const seen = [];
  let view = 0;
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const text = Buffer.concat(chunks).toString('utf8');
      seen.push({
        method: req.method,
        url: req.url,
        auth: req.headers.authorization,
        body: text ? JSON.parse(text) : null,
      });
      let answer;
      if (req.url === '/api/model-picker') answer = [200, { entries, notes }];
      else if (req.url === '/api/model-picker/loads') answer = [200, views[Math.min(view++, views.length - 1)]];
      else answer = asked;
      if (answer === null) return req.socket.destroy();
      res.writeHead(answer[0], { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(answer[1]));
    });
  });
  servers.push(server);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { url: `http://127.0.0.1:${server.address().port}`, seen };
}

afterEach(async () => {
  while (servers.length > 0) {
    const s = servers.pop();
    s.closeAllConnections();
    await new Promise((resolve) => s.close(resolve));
  }
});

function run(gw, args) {
  const env = { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, HARNESS_URL: gw.url, HARNESS_TOKEN: 'owner-stand-in' };
  const child = spawn(process.execPath, [CLI, 'models', ...args], { env });
  let stdout = '';
  let stderr = '';
  child.stdout.on('data', (d) => (stdout += d));
  child.stderr.on('data', (d) => (stderr += d));
  return new Promise((resolve) => child.on('close', (code) => resolve({ code, stdout, stderr })));
}

const urls = (gw) => gw.seen.map((r) => r.url);
const idle = (last) => ({ busy: null, last });
const ended = (model, action, result, message) => idle({ model, action, result, message });

describe('models', () => {
  it('lists what the gateway reports, and says unknown where it reports nothing', async () => {
    const gw = await gateway({
      entries: [
        entry('ollama', 'alpha:1b', {
          loaded: value(true),
          disk_gb: value(1.5),
          declared_ctx: value(8192),
          loaded_ctx: value(4096),
        }),
        entry('lmstudio', 'beta'),
      ],
      notes: ['A note from the gateway.'],
    });
    const done = await run(gw, []);
    assert.equal(done.code, 0, done.stderr);
    const [first, second] = done.stdout.split('\nbeta');
    assert.match(first, /alpha:1b {2}\[ollama\]/);
    assert.match(first, /where: This computer \| loaded \(reported\) \| size: 1\.5 GB \(reported\)/);
    assert.match(first, /context 8192 tokens \(reported\), loaded with 4096 tokens \(reported\)/);
    assert.match(second, /loaded: unknown \| size: unknown \| context: unknown/);
    assert.match(second, /Note: A note from the gateway\./);
    assert.deepEqual(gw.seen, [{ method: 'POST', url: '/api/model-picker', auth: 'Bearer owner-stand-in', body: {} }]);
  });

  it("prints the gateway's answer with --json", async () => {
    const entries = [entry('ollama', 'alpha')];
    const gw = await gateway({ entries, notes: ['n'] });
    const done = await run(gw, ['--json']);
    assert.equal(done.code, 0, done.stderr);
    assert.deepEqual(JSON.parse(done.stdout), { entries, notes: ['n'] });
  });

  it('takes control and formatting characters out of what it prints', async () => {
    const gw = await gateway({ entries: [entry('ollama', 'al\u001b[2Kpha', { name: 'a\r\nb\u202ec\u009bd' })] });
    const done = await run(gw, []);
    assert.equal(done.code, 0, done.stderr);
    assert.match(done.stdout, /al\[2Kpha/);
    assert.match(done.stdout, /name: abcd /);
    assert.doesNotMatch(done.stdout, /[\u001b\r\u202e\u009b]/);
  });

  it('rejects arguments it does not know, before asking anything', async () => {
    for (const args of [['load'], ['load', 'a', 'b'], ['remove', 'a'], ['--provider', 'ollama'], ['--force']]) {
      assert.equal(parseModelsArgs(args).ok, false, args.join(' '));
    }
    const gw = await gateway();
    const done = await run(gw, ['load']);
    assert.equal(done.code, 1);
    assert.match(done.stderr, /Usage:/);
    assert.deepEqual(gw.seen, []);
  });
});

describe('models load and unload', () => {
  it('loads the model named and says what the gateway says once it has ended', async () => {
    const gw = await gateway({
      entries: [entry('ollama', 'alpha'), entry('ollama', 'other')],
      views: [
        { ollama: { busy: { model: 'alpha', action: 'load' }, last: null } },
        { ollama: ended('alpha', 'load', 'loaded', 'Ollama lists it as loaded.') },
      ],
    });
    const done = await run(gw, ['load', 'alpha']);
    assert.equal(done.code, 0, done.stderr);
    assert.equal(done.stdout.trim(), 'Loaded: Ollama lists it as loaded.');
    assert.deepEqual(urls(gw), [
      '/api/model-picker',
      '/api/model-picker/load',
      '/api/model-picker/loads',
      '/api/model-picker/loads',
    ]);
    assert.deepEqual(gw.seen[1].body, { provider: 'ollama', model_id: 'alpha', hosted: false });
    assert.equal(gw.seen[1].auth, 'Bearer owner-stand-in');
  });

  it('exits 1 when the model did not load, with the reason', async () => {
    const view = { ollama: ended('alpha', 'load', 'not_loaded', 'Ollama refused: no room') };
    const gw = await gateway({ entries: [entry('ollama', 'alpha')], views: [view] });
    const done = await run(gw, ['load', 'alpha']);
    assert.equal(done.code, 1);
    assert.equal(done.stdout, '');
    assert.match(done.stderr, /Not loaded: Ollama refused: no room/);

    const json = await run(gw, ['load', 'alpha', '--json']);
    assert.equal(json.code, 1);
    assert.deepEqual(JSON.parse(json.stderr), view);
  });

  it('reports a refusal and asks for nothing more', async () => {
    const gw = await gateway({
      entries: [entry('llamacpp', '/m/a.gguf')],
      asked: [409, { error: 'Starting this one stops another.', needs: 'replace' }],
    });
    const done = await run(gw, ['load', '/m/a.gguf']);
    assert.equal(done.code, 1);
    assert.match(done.stderr, /Refused: Starting this one stops another\. To go ahead, use TOOL's model list/);
    assert.deepEqual(urls(gw), ['/api/model-picker', '/api/model-picker/load']);
    assert.deepEqual(gw.seen[1].body, { provider: 'llamacpp', model_id: '/m/a.gguf', hosted: false });
  });

  it('says it could not confirm when the answer is lost', async () => {
    const gw = await gateway({ entries: [entry('ollama', 'alpha')], asked: null });
    const done = await run(gw, ['load', 'alpha']);
    assert.equal(done.code, 1);
    assert.match(done.stderr, /Could not confirm that the load was started/);
    assert.equal(done.stdout, '');
  });

  it("does not take another action's result for its own", async () => {
    const gw = await gateway({
      entries: [entry('ollama', 'alpha')],
      views: [{ ollama: ended('other', 'load', 'loaded', 'Ollama lists it as loaded.') }],
    });
    const done = await run(gw, ['load', 'alpha']);
    assert.equal(done.code, 1);
    assert.equal(done.stdout, '');
    assert.match(done.stderr, /Could not confirm how the load ended/);
  });

  it("goes by the server's state once the gateway has dropped the start's own line", async () => {
    for (const [state, code] of [['ready', 0], ['failed', 1]]) {
      const gw = await gateway({
        entries: [entry('llamacpp', '/m/a.gguf')],
        views: [{ llamacpp: { busy: null, last: null, server: { state, model: 'a', reason: null } } }],
      });
      const done = await run(gw, ['load', '/m/a.gguf']);
      assert.equal(done.code, code, done.stderr);
      assert.match(done.stdout + done.stderr, new RegExp(`llama\\.cpp server: ${state}, model a`));
    }
  });

  it('refuses an id that fits several models, with the list, until told which', async () => {
    const entries = [entry('ollama', 'same'), entry('llamacpp', 'same'), entry('llamacpp', 'same', { hosted: true })];
    const view = {
      llamacpp: ended('same', 'stop', 'not_loaded', 'The server was stopped.'),
    };
    const gw = await gateway({ entries, views: [view] });
    const done = await run(gw, ['unload', 'same']);
    assert.equal(done.code, 1);
    assert.match(done.stderr, /fits several models/);
    assert.match(done.stderr, /same {2}\[ollama\]/);
    assert.match(done.stderr, /same {2}\[llamacpp\] {2}\(TOOL's llama\.cpp server\)/);
    assert.deepEqual(urls(gw), ['/api/model-picker']);

    const chosen = await run(gw, ['unload', 'same', '--provider', 'llamacpp', '--hosted']);
    assert.equal(chosen.code, 0, chosen.stderr);
    assert.equal(chosen.stdout.trim(), 'Unloaded: The server was stopped.');
    const sent = gw.seen.find((r) => r.url === '/api/model-picker/unload');
    assert.deepEqual(sent.body, { provider: 'llamacpp', model_id: 'same', hosted: true });
  });

  it("finds TOOL's server by its file, and asks under the server's own key", async () => {
    const server = entry('llamacpp', 'a', { hosted: true, aka: [{ provider: 'llamacpp', model_id: '/m/a.gguf' }] });
    const gw = await gateway({
      entries: [server],
      views: [{ llamacpp: ended('a', 'stop', 'unknown', 'TOOL could not tell whether the server ended.') }],
    });
    const done = await run(gw, ['unload', '/m/a.gguf']);
    assert.equal(done.code, 1);
    assert.match(done.stderr, /Could not confirm: TOOL could not tell whether the server ended\./);
    assert.deepEqual(gw.seen[1].body, { provider: 'llamacpp', model_id: 'a', hosted: true });
  });

  it('loads nothing for an id that is not listed', async () => {
    const gw = await gateway({ entries: [entry('ollama', 'alpha:latest')] });
    const done = await run(gw, ['load', 'alpha']);
    assert.equal(done.code, 1);
    assert.match(done.stderr, /No listed model has that id/);
    assert.deepEqual(urls(gw), ['/api/model-picker']);
  });
});
