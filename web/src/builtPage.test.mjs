// The built page loads only TOOL's own files, as the rules the gateway sends
// with it say (gateway/src/page_rules.rs). The page is built here, so this never
// reads an older build.

import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { build } from 'vite';
import { readTags } from './htmlTags.test-helper.mjs';

const web = fileURLToPath(new URL('..', import.meta.url));
const out = mkdtempSync(join(tmpdir(), 'tool-built-page-'));
const remove = () => rmSync(out, { recursive: true, force: true, maxRetries: 5 });
after(remove);
try {
  await build({ root: web, logLevel: 'silent', build: { outDir: out, emptyOutDir: true } });
} catch (error) {
  remove();
  throw error;
}

const built = (name) => readFileSync(join(out, name), 'utf8');
const page = built('index.html');
const tags = readTags(page);
const scripts = tags.filter((t) => t.name === 'script').map((t) => ({ ...t, src: t.attrs.src }));
/** An address on the gateway that serves the page. */
const own = (address) => address.startsWith('/') && !address.startsWith('//');

const sources = (dir) =>
  readdirSync(dir, { recursive: true, encoding: 'utf8' })
    .filter((name) => /\.tsx?$/.test(name))
    .map((name) => ({ name: name.replaceAll('\\', '/'), text: readFileSync(join(dir, name), 'utf8') }));
const source = sources(join(web, 'src'));

describe('the reader of the page', () => {
  const names = (html) => readTags(html).map((t) => t.name);
  const attrs = (html) => readTags(html)[0].attrs;

  it('reads names in any case, and values however they are quoted', () => {
    assert.deepEqual(names('<SCRIPT SRC="/a.js"></Script >'), ['script', '/script']);
    assert.deepEqual(attrs(`<A HREF='/A' id=b hidden>`), { href: '/A', id: 'b', hidden: '' });
    assert.deepEqual(attrs('<a title="x > y" href="/z">'), { title: 'x > y', href: '/z' });
  });

  it('counts nothing inside a comment', () => {
    assert.deepEqual(names('<!-- <script></script> --><p>'), ['p']);
    assert.deepEqual(names('<!-- <!-- --><p>'), ['p']);
    assert.throws(() => readTags('<p><!-- <script>'), /no -->/);
  });

  it('ends a comment where a browser does', () => {
    const script = ['script', '/script'];
    for (const before of ['<!-- a --!>', '<!-->', '<!--->', '<! <!-- >', '<? <!-- >', '</ <!-- >']) {
      assert.deepEqual(names(`${before}<script></script><!-- -->`), script, before);
    }
    assert.deepEqual(names('</p a="><!--"><script></script><!-- -->'), ['/p', ...script]);
  });

  it('keeps what a script holds as its own', () => {
    const [script, ...rest] = readTags(`<script>a = '<b></scripts>'</script>`);
    assert.equal(script.body, `a = '<b></scripts>'`);
    assert.deepEqual(rest.map((t) => t.name), ['/script']);
  });
});

describe('the built page', () => {
  it('has no script, style or handler written into it', () => {
    assert.ok(scripts.length >= 3, page);
    for (const { body, src, attrs } of scripts) {
      assert.ok(src, `a script without a file: ${JSON.stringify(attrs)} ${body}`);
      assert.equal(body.trim(), '');
    }
    for (const { name, attrs } of tags) {
      assert.notEqual(name, 'style', page);
      for (const [key, value] of Object.entries(attrs)) {
        assert.ok(key !== 'style' && !key.startsWith('on'), `${name} has ${key}`);
        if (['src', 'href', 'action', 'formaction'].includes(key)) assert.doesNotMatch(value, /javascript:/i);
      }
    }
  });

  it('names only addresses on the gateway, and files that are there', () => {
    const named = tags.flatMap((t) => [t.attrs.src, t.attrs.href]).filter((a) => a !== undefined);
    assert.ok(named.length >= 5, page);
    for (const address of named) {
      assert.ok(own(address), address);
      assert.ok(existsSync(join(out, address)), address);
    }
  });

  it('runs the look script in the head before anything is painted', () => {
    const look = scripts.find((s) => s.src === '/look.js');
    const at = tags.findIndex((t) => t.name === 'script' && t.attrs.src === '/look.js');
    assert.ok(at >= 0 && at < tags.findIndex((t) => t.name === '/head'), page);
    for (const key of ['defer', 'async', 'type']) assert.ok(!Object.hasOwn(look.attrs, key), key);
  });

  it('can open without the server: the worker keeps every script it names outside assets', () => {
    const kept = /SHELL_ASSETS = \[([^\]]*)\]/.exec(built('sw.js'))[1];
    for (const { src } of scripts) {
      if (!src.startsWith('/assets/')) assert.ok(kept.includes(`'${src}'`), `${src} is not in sw.js`);
    }
  });

  it('asks the server again for the scripts whose names an update does not change', () => {
    const on = {};
    const asked = [];
    const fetch = (request, options) => {
      asked.push(options?.cache);
      return Promise.reject(new Error('not reached'));
    };
    const self = { addEventListener: (type, handler) => (on[type] = handler) };
    new Function('self', 'fetch', 'caches', built('sw.js'))(self, fetch, { match: () => undefined });
    for (const path of ['/look.js', '/register-worker.js', '/assets/a.js']) {
      const request = { url: `http://127.0.0.1${path}`, mode: 'no-cors', method: 'GET' };
      on.fetch({ request, respondWith: () => {} });
    }
    assert.deepEqual(asked, ['no-cache', 'no-cache', undefined]);
  });

  it('has style sheets that load nothing from outside', () => {
    const sheets = readdirSync(join(out, 'assets')).filter((name) => name.endsWith('.css'));
    assert.ok(sheets.length > 0);
    for (const name of sheets) {
      const css = built(join('assets', name));
      assert.doesNotMatch(css, /@import/, name);
      for (const [, address] of css.matchAll(/url\(\s*["']?([^"')]*)/g)) {
        assert.ok(own(address) || address.startsWith('data:image/'), `${name}: ${address}`);
      }
    }
  });
});

describe('what the screens add to the page', () => {
  it('is no style element or markup of their own', () => {
    for (const { name, text } of source) {
      const written = /<style[\s>]|dangerouslySetInnerHTML|setAttribute\(\s*['"`]style|srcDoc/i;
      assert.doesNotMatch(text, written, `${name}: put styles in a .css file`);
    }
  });

  // The rules allow no blob: address for a picture or sound. These make one only
  // for a file to save; look at what a new one is for before adding it.
  it('makes blob: addresses only to save files', () => {
    const making = source.filter((f) => f.text.includes('createObjectURL')).map((f) => f.name);
    assert.deepEqual(making.sort(), [
      'components/MemoryLedgerSection.tsx',
      'components/OwnCommandsCard.tsx',
      'components/SkillPacksPanel.tsx',
      'components/TracePanel.tsx',
      'mobile/artifacts/ArtifactsScreen.tsx',
    ]);
  });
});
