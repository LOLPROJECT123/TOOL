// The command as it is run: its own process, its exit code and its two streams.
// The gateway here is a stand-in on this computer, and so is any proxy.

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import http from 'node:http';
import { afterEach, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { call, directFetch, validateBaseUrl } from './harness-cli.mjs';

const CLI = fileURLToPath(new URL('./harness-cli.mjs', import.meta.url));
const servers = [];

async function serve(handler, host = '127.0.0.1') {
  const server = http.createServer(handler);
  server.on('connect', (req, socket) => socket.destroy());
  servers.push(server);
  await new Promise((resolve) => server.listen(0, host, resolve));
  const name = host.includes(':') ? `[${host}]` : host;
  return `http://${name}:${server.address().port}`;
}

/** Answers every request the same way, and keeps what was asked. */
async function stand(status, body, host) {
  const seen = [];
  const url = await serve((req, res) => {
    seen.push({ url: req.url, auth: req.headers.authorization });
    req.resume();
    req.on('end', () => {
      res.writeHead(status, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(body));
    });
  }, host);
  return { url, seen };
}

afterEach(async () => {
  while (servers.length > 0) {
    const s = servers.pop();
    s.closeAllConnections();
    await new Promise((resolve) => s.close(resolve));
  }
});

/** Runs the command with only the given variables (and what Node needs to start). */
function run(args, env = {}, nodeFlags = []) {
  const base = { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot };
  const child = spawn(process.execPath, [...nodeFlags, CLI, ...args], { env: { ...base, ...env } });
  let stdout = '';
  let stderr = '';
  child.stdout.on('data', (d) => (stdout += d));
  child.stderr.on('data', (d) => (stderr += d));
  return new Promise((resolve) => child.on('close', (code) => resolve({ code, stdout, stderr })));
}

const DELEGATE = ['delegate', '--caps', 'tools.call'];
const EVERY_COMMAND = [['sessions'], ['approvals'], ['approve', 'AB12'], ['deny', 'AB12'], ['exec', 's1', 'ls'], DELEGATE, ['airplane-test']];

describe('which addresses are this computer', () => {
  for (const origin of ['http://localhost:7700', 'http://[::1]:7700', 'http://127.0.0.2:7700']) {
    it(`accepts ${origin}`, async () => {
      assert.deepEqual(validateBaseUrl(origin), { ok: true, origin });
      let asked;
      await call('/api/health', 'GET', undefined, undefined, {
        baseUrl: origin,
        token: null,
        fetchImpl: async (url) => {
          asked = url;
          return new Response('{}');
        },
      });
      assert.equal(asked, `${origin}/api/health`);
    });
  }
});

describe('delegate and its token', () => {
  it('sends HARNESS_AGENT_TOKEN, not HARNESS_TOKEN', async () => {
    const gw = await stand(201, { token: 'hpa_new_helper' });
    const done = await run(DELEGATE, {
      HARNESS_URL: gw.url,
      HARNESS_TOKEN: 'owner-stand-in',
      HARNESS_AGENT_TOKEN: 'hpa_agent_stand_in',
    });
    assert.equal(done.code, 0, done.stderr);
    assert.match(done.stdout, /hpa_new_helper/);
    assert.equal(done.stderr, '');
    assert.deepEqual(gw.seen, [{ url: '/api/principals/agents/delegate', auth: 'Bearer hpa_agent_stand_in' }]);
  });

  it('has no fallback to HARNESS_TOKEN, and names the variable it needs', async () => {
    const gw = await stand(201, { token: 'hpa_new_helper' });
    const done = await run(DELEGATE, { HARNESS_URL: gw.url, HARNESS_TOKEN: 'owner-stand-in' });
    assert.equal(done.code, 1);
    assert.equal(done.stdout, '');
    assert.match(done.stderr, /HARNESS_AGENT_TOKEN/);
    assert.ok(!done.stderr.includes('owner-stand-in'));
    assert.deepEqual(gw.seen, []);
  });

  it('leaves the other commands on HARNESS_TOKEN', async () => {
    const gw = await stand(200, []);
    const done = await run(['sessions'], {
      HARNESS_URL: gw.url,
      HARNESS_TOKEN: 'owner-stand-in',
      HARNESS_AGENT_TOKEN: 'hpa_agent_stand_in',
    });
    assert.equal(done.code, 0, done.stderr);
    assert.deepEqual(gw.seen, [{ url: '/api/sessions', auth: 'Bearer owner-stand-in' }]);
  });
});

describe('exit codes and streams', () => {
  it('help exits 0', async () => {
    const done = await run(['help']);
    assert.equal(done.code, 0);
    assert.match(done.stdout, /HARNESS_AGENT_TOKEN/);
  });

  for (const args of EVERY_COMMAND) {
    it(`${args[0]} exits 1 and writes the refusal to stderr`, async () => {
      const gw = await stand(403, { error: 'Refused by the stand-in.' });
      const done = await run(args, { HARNESS_URL: gw.url, HARNESS_AGENT_TOKEN: 'hpa_agent_stand_in' });
      assert.equal(done.code, 1, done.stderr);
      assert.equal(done.stdout, '');
      assert.deepEqual(JSON.parse(done.stderr), { error: 'Refused by the stand-in.' });
    });
  }

  it('does not repeat what it does not know', async () => {
    for (const args of [['hpa_pasted_here'], [...DELEGATE, 'hpa_pasted_here'], ['delegate', '--caps', 'hpa_pasted_here']]) {
      const done = await run(args, { HARNESS_AGENT_TOKEN: 'hpa_agent_stand_in' });
      assert.equal(done.code, 1);
      assert.ok(!`${done.stdout}${done.stderr}`.includes('hpa_pasted_here'), done.stderr);
    }
  });

  it('help does not print a user name or password from HARNESS_URL', async () => {
    for (const url of ['http://someone:word-stand-in@127.0.0.1:7700', 'someone:word-stand-in@nowhere']) {
      const done = await run(['help'], { HARNESS_URL: url });
      assert.equal(done.code, 0);
      assert.ok(!done.stdout.includes('word-stand-in'), done.stdout);
      assert.ok(!done.stdout.includes('someone'), done.stdout);
    }
  });
});

describe('a proxy named in the environment', () => {
  // An older Node does not know the switch, and would not start with it.
  const knowsSwitch = process.allowedNodeEnvironmentFlags.has('--use-env-proxy');
  const ways = [
    ['NODE_USE_ENV_PROXY=1', { NODE_USE_ENV_PROXY: '1' }, []],
    ['only the proxy variables', {}, []],
    ...(knowsSwitch
      ? [
          ['--use-env-proxy', {}, ['--use-env-proxy']],
          ['--use_env_proxy', {}, ['--use_env_proxy']],
          ['a quoted NODE_OPTIONS', { NODE_OPTIONS: '"--use-env-proxy"' }, []],
        ]
      : []),
  ];

  for (const [how, env, flags] of ways) {
    it(`gets nothing, with ${how}`, async () => {
      const proxy = await stand(200, { from: 'the proxy' });
      for (const host of ['127.0.0.1', 'localhost']) {
        for (const args of EVERY_COMMAND) {
          const gw = await stand(200, { from: 'the gateway' });
          const done = await run(
            args,
            {
              ...env,
              HARNESS_URL: gw.url.replace('127.0.0.1', host),
              HARNESS_TOKEN: 'owner-stand-in',
              HARNESS_AGENT_TOKEN: 'hpa_agent_stand_in',
              HTTP_PROXY: proxy.url,
              HTTPS_PROXY: proxy.url,
              http_proxy: proxy.url,
              https_proxy: proxy.url,
            },
            flags,
          );
          assert.equal(done.code, 0, `${args[0]} ${host}: ${done.stderr}`);
          assert.match(done.stdout, /the gateway/);
          assert.equal(gw.seen.length, 1, `${args[0]} ${host}`);
        }
      }
      assert.deepEqual(proxy.seen, []);
    });
  }

  it('gets nothing for an IPv6 address either', async () => {
    const proxy = await stand(200, { from: 'the proxy' });
    const gw = await stand(200, { from: 'the gateway' }, '::1');
    const done = await run(['sessions'], { HARNESS_URL: gw.url, NODE_USE_ENV_PROXY: '1', HTTP_PROXY: proxy.url });
    assert.equal(done.code, 0, done.stderr);
    assert.equal(gw.seen.length, 1);
    assert.deepEqual(proxy.seen, []);
  });
});

describe('the direct connection', () => {
  const env = (url) => ({ HARNESS_URL: url, HARNESS_TOKEN: 'owner-stand-in' });

  it('does not follow a redirect', async () => {
    const elsewhere = await stand(200, {});
    for (const status of [301, 302, 303, 307, 308]) {
      const url = await serve((req, res) => {
        res.writeHead(status, { Location: `${elsewhere.url}/there` });
        res.end();
      });
      const done = await run(['sessions'], env(url));
      assert.equal(done.code, 1, String(status));
      assert.match(done.stderr, /No usable answer from the gateway: the answer was a redirect/);
    }
    assert.deepEqual(elsewhere.seen, []);
  });

  it('names neither the address nor the token when there is no answer', async () => {
    const url = await serve(() => {});
    const port = new URL(url).port;
    await new Promise((resolve) => servers.pop().close(resolve));
    for (const host of ['127.0.0.1', 'localhost']) {
      const done = await run(['sessions'], env(`http://${host}:${port}`));
      assert.equal(done.code, 1);
      assert.match(done.stderr, /Could not reach gateway: ECONNREFUSED/);
      for (const part of [port, '127.0.0.1', 'localhost', 'owner-stand-in']) assert.ok(!done.stderr.includes(part), done.stderr);
    }
  });

  it('takes a name only when it resolves to this computer', async () => {
    const gw = await stand(200, {});
    const url = gw.url.replace('127.0.0.1', 'localhost');
    const answers = (...found) => (name, options, done) =>
      options.all ? done(null, found) : done(null, found[0].address, found[0].family);
    const there = { address: '192.0.2.1', family: 4 };
    const here = { address: '127.0.0.1', family: 4 };
    for (const found of [[there], [here, there]]) {
      await assert.rejects(directFetch(`${url}/x`, { method: 'GET' }, { lookup: answers(...found), idleMs: 500 }), {
        message: 'the name does not resolve to this computer',
        sent: false,
      });
    }
    assert.deepEqual(gw.seen, []);
    const got = await directFetch(`${url}/x`, { method: 'GET' }, { lookup: answers(here) });
    assert.equal(got.status, 200);
  });

  /** A gateway that starts to answer and then goes away. */
  const cutOff = (status, headers = {}) =>
    serve((req, res) => {
      req.resume();
      res.writeHead(status, headers);
      res.write('{"token":', () => res.socket.destroy());
    });
  const agent = (url) => ({ HARNESS_URL: url, HARNESS_AGENT_TOKEN: 'hpa_agent_stand_in' });
  const MADE = ' A token may have been made; check the list and revoke it.';

  for (const [how, gateway] of [
    ['empty', () => serve((req, res) => res.end())],
    ['not JSON', () => serve((req, res) => res.end('<html>'))],
    ['a 204', () => serve((req, res) => res.writeHead(204).end())],
    ['cut off', () => cutOff(201)],
    ['cut off and ends like a whole one', () => serve((req, res) => res.writeHead(200, { Connection: 'close' }).end('{"a":'))],
  ]) {
    it(`does not count an answer that is ${how} as success`, async () => {
      for (const args of EVERY_COMMAND) {
        const done = await run(args, agent(await gateway()));
        assert.equal(done.code, 1, args[0]);
        assert.equal(done.stdout, '');
        const made = args[0] === 'delegate' ? MADE : '';
        assert.deepEqual(JSON.parse(done.stderr), { error: `The answer could not be read.${made}` }, args[0]);
      }
    });
  }

  it('says there was no usable answer when the request may have arrived', async () => {
    for (const gateway of [() => serve((req) => req.socket.destroy()), () => cutOff(500)]) {
      for (const args of [['sessions'], DELEGATE]) {
        const done = await run(args, agent(await gateway()));
        assert.equal(done.code, 1);
        const made = args[0] === 'delegate' ? `.${MADE}` : '';
        assert.deepEqual(JSON.parse(done.stderr), { error: `No usable answer from the gateway: ECONNRESET${made}` });
      }
    }
  });

  it('gives up on an answer that does not come', async () => {
    const url = await serve(() => {});
    await assert.rejects(directFetch(`${url}/x`, { method: 'GET' }, { idleMs: 100 }), /no answer in time/);
  });

  it('gives up on an answer that stops half way', async () => {
    const url = await serve((req, res) => {
      res.writeHead(200);
      res.write('{');
    });
    await assert.rejects(directFetch(`${url}/x`, { method: 'GET' }, { idleMs: 100 }), /no answer in time/);
  });

  it('takes no more than the size limit', async () => {
    const url = await serve((req, res) => res.end('x'.repeat(2000)));
    await assert.rejects(directFetch(`${url}/x`, { method: 'GET' }, { maxBytes: 1000 }), /too large/);
    const whole = await directFetch(`${url}/x`, { method: 'GET' }, { maxBytes: 2000 });
    assert.equal((await whole.text()).length, 2000);
  });
});
