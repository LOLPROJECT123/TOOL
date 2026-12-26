import assert from 'node:assert/strict';
import http from 'node:http';
import { afterEach, describe, it } from 'node:test';
import { call, parseDelegateArgs, runDelegate, validateBaseUrl } from './harness-cli.mjs';

const servers = [];

async function startServer(handler) {
  const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const raw = Buffer.concat(chunks).toString('utf8');
    let body = null;
    if (raw.length > 0) {
      try {
        body = JSON.parse(raw);
      } catch {
        body = raw;
      }
    }
    handler({ req, res, body });
  });
  servers.push(server);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  return `http://127.0.0.1:${port}`;
}

afterEach(async () => {
  while (servers.length > 0) {
    const s = servers.pop();
    await new Promise((resolve) => s.close(resolve));
  }
});

describe('harness-cli delegate', () => {
  it('parses strict DelegateReq args, deduplicates valid caps, and rejects invalid/duplicate flags', () => {
    const ok = parseDelegateArgs([
      '--caps', 'tools.call,tools.call,sandbox.exec',
      '--mode', 'workspace_write',
      '--ttl', '30',
      '--max-calls', '10',
    ]);
    assert.equal(ok.ok, true);
    assert.deepEqual(ok.body, {
      caps: ['tools.call', 'sandbox.exec'],
      max_sandbox_mode: 'workspace_write',
      ttl_minutes: 30,
      max_calls: 10,
    });

    const minimal = parseDelegateArgs(['--caps', 'tools.call']);
    assert.equal(minimal.ok, true);
    assert.deepEqual(minimal.body, { caps: ['tools.call'] });

    assert.equal(parseDelegateArgs([]).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--unknown', '1']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', '-m']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'not.a.cap']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call,']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--mode', 'read_only', '--mode', 'container']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--caps', 'devices']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--ttl', '5', '--ttl', '10']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--max-calls', '1', '--max-calls', '2']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--mode', 'host']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--ttl', '0']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--ttl', '10081']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--ttl', 'abc']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--max-calls', '0']).ok, false);
    assert.equal(parseDelegateArgs(['--caps', 'tools.call', '--max-calls', '1.5']).ok, false);
  });

  it('rejects non-loopback or malformed HARNESS_URL before sending any request', async () => {
    const badUrls = [
      'http://evil.example:7700',
      'http://0.0.0.0:7700',
      'http://127.0.0.1.evil.example',
      'http://127.0.0.1:7700?x=',
      'http://127.0.0.1:7700#frag',
      'http://127.0.0.1:7700/subpath',
      'http://user:pass@127.0.0.1:7700',
      'http://[::ffff:127.0.0.1]:7700',
      'file:///etc/passwd',
    ];
    for (const badUrl of badUrls) {
      assert.equal(validateBaseUrl(badUrl).ok, false, badUrl);
      let called = false;
      const result = await runDelegate(['--caps', 'tools.call'], {
        baseUrl: badUrl,
        token: 'hpa_secret',
        fetchImpl: async () => {
          called = true;
          throw new Error('must not be called');
        },
      });
      assert.equal(result.ok, false, badUrl);
      assert.equal(result.status, 0, badUrl);
      assert.equal(called, false, badUrl);
      assert.equal(result.data.error.includes('pass'), false, badUrl);
    }
  });

  it('normalizes trailing slash on loopback baseUrl', async () => {
    let seenUrl;
    const baseUrl = await startServer(({ req, res }) => {
      seenUrl = req.url;
      res.writeHead(201, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ token: 'hpa_helper_slash' }));
    });

    const result = await runDelegate(['--caps', 'tools.call'], {
      baseUrl: `${baseUrl}/`,
      token: 'hpa_parent_secret',
    });
    assert.equal(result.ok, true);
    assert.equal(seenUrl, '/api/principals/agents/delegate');
  });

  it('refuses CRLF, whitespace, or non-ASCII tokens without echoing them', async () => {
    const badTokens = [
      'hpa_abc\r\nX-Injected: 1',
      'hpa_abc def',
      'hpa_ leading',
      'hpa_nonascii_é',
    ];
    for (const bad of badTokens) {
      let called = false;
      const result = await runDelegate(['--caps', 'tools.call'], {
        baseUrl: 'http://127.0.0.1:7700',
        token: bad,
        fetchImpl: async () => {
          called = true;
          throw new Error('must not be called');
        },
      });
      assert.equal(result.ok, false);
      assert.equal(called, false);
      assert.equal(result.data.error.includes('hpa_'), false);
    }
  });

  it('does not fall back to the environment when explicit token is null', async (t) => {
    const prev = [process.env.HARNESS_TOKEN, process.env.HARNESS_AGENT_TOKEN];
    process.env.HARNESS_TOKEN = 'hpa_ambient_token';
    process.env.HARNESS_AGENT_TOKEN = 'hpa_ambient_agent_token';
    t.after(() => {
      for (const [i, name] of ['HARNESS_TOKEN', 'HARNESS_AGENT_TOKEN'].entries()) {
        if (prev[i] === undefined) delete process.env[name];
        else process.env[name] = prev[i];
      }
    });

    let called = false;
    const result = await runDelegate(['--caps', 'tools.call'], {
      baseUrl: 'http://127.0.0.1:7700',
      token: null,
      fetchImpl: async () => {
        called = true;
        throw new Error('must not be called');
      },
    });
    assert.equal(result.ok, false);
    assert.equal(called, false);
    assert.match(result.data.error, /HARNESS_AGENT_TOKEN/);

    let seenAuth;
    await call('/api/sessions', 'GET', undefined, undefined, {
      baseUrl: 'http://127.0.0.1:7700',
      token: null,
      fetchImpl: async (_url, init) => {
        seenAuth = init.headers.Authorization;
        return new Response('[]', { status: 200 });
      },
    });
    assert.equal(seenAuth, undefined);
  });

  it('refuses a missing agent token without sending any HTTP request', async () => {
    let called = false;
    const baseUrl = await startServer(({ res }) => {
      called = true;
      res.writeHead(201, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ token: 'hpa_nope' }));
    });

    const result = await runDelegate(['--caps', 'tools.call'], { baseUrl, token: '' });
    assert.equal(result.ok, false);
    assert.equal(called, false);
    assert.match(result.data.error, /HARNESS_AGENT_TOKEN/);
  });

  it('posts strict DelegateReq with Authorization Bearer token, redirect error, and returns 201 JSON', async () => {
    let seen;
    const baseUrl = await startServer(({ req, res, body }) => {
      seen = {
        method: req.method,
        url: req.url,
        auth: req.headers.authorization,
        body,
      };
      res.writeHead(201, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ token: 'hpa_helper_123', principal: { agent_id: 'sub:abc' } }));
    });

    let seenRedirect;
    const result = await runDelegate(
      ['--caps', 'tools.call,sandbox.exec', '--mode', 'read_only', '--ttl', '45', '--max-calls', '5'],
      {
        baseUrl,
        token: 'hpa_parent_secret',
        fetchImpl: (url, init) => {
          seenRedirect = init.redirect;
          return fetch(url, init);
        },
      },
    );

    assert.equal(seenRedirect, 'error');
    assert.equal(result.ok, true);
    assert.equal(result.status, 201);
    assert.equal(result.data.token, 'hpa_helper_123');
    assert.deepEqual(seen, {
      method: 'POST',
      url: '/api/principals/agents/delegate',
      auth: 'Bearer hpa_parent_secret',
      body: {
        caps: ['tools.call', 'sandbox.exec'],
        max_sandbox_mode: 'read_only',
        ttl_minutes: 45,
        max_calls: 5,
      },
    });
  });

  it('handles fetch rejections and empty non-2xx bodies cleanly without repeating the token', async () => {
    const netFail = await runDelegate(['--caps', 'tools.call'], {
      baseUrl: 'http://127.0.0.1:7700',
      token: 'hpa_secret_xyz',
      fetchImpl: async () => {
        const err = new Error('fetch failed');
        err.cause = new Error('ECONNREFUSED for hpa_secret_xyz');
        throw err;
      },
    });
    assert.equal(netFail.ok, false);
    assert.equal(netFail.status, 0);
    assert.match(netFail.data.error, /Could not reach gateway/);
    assert.match(netFail.data.error, /ECONNREFUSED/);
    assert.equal(netFail.data.error.includes('hpa_secret_xyz'), false);

    const baseUrl = await startServer(({ res }) => {
      res.writeHead(403);
      res.end('');
    });
    const emptyErr = await runDelegate(['--caps', 'tools.call'], {
      baseUrl,
      token: 'hpa_parent_secret',
    });
    assert.equal(emptyErr.ok, false);
    assert.equal(emptyErr.status, 403);
    assert.deepEqual(emptyErr.data, { error: 'Request failed (HTTP 403).' });
  });

  it('surfaces 403 and 429 JSON errors cleanly', async () => {
    for (const status of [403, 429]) {
      const baseUrl = await startServer(({ res }) => {
        res.writeHead(status, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: `refused-${status}` }));
      });
      const result = await runDelegate(['--caps', 'tools.call'], {
        baseUrl,
        token: 'hpa_parent_secret',
      });
      assert.equal(result.ok, false);
      assert.equal(result.status, status);
      assert.equal(result.data.error, `refused-${status}`);
    }
  });
});
