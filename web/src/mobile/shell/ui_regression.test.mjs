import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { meetsWcagAA } from '../../i18n/a11yAudit.ts';
import { ICONS } from './iconPaths.ts';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const MOBILE_DIR = path.resolve(__dirname, '..');
const SRC_DIR = path.resolve(MOBILE_DIR, '..');
const WEB_DIR = path.resolve(SRC_DIR, '..');
const REPO_ROOT = path.resolve(WEB_DIR, '..');
const ONBOARDING_DIR = path.join(SRC_DIR, 'components', 'onboarding');
const DESKTOP_PARITY_DIR = path.join(SRC_DIR, 'components', 'desktop-parity');
const QUOTE_SIDE_DIR = path.join(SRC_DIR, 'components', 'quote-side');
const USAGE_METER_DIR = path.join(SRC_DIR, 'components', 'usage-meter');
const I18N_DIR = path.join(SRC_DIR, 'i18n');
const THEME_CSS_PATH = path.join(MOBILE_DIR, 'theme.css');
const MANIFEST_PATH = path.join(REPO_ROOT, 'mobile-shell', 'manifest.json');

const EXPECTED_TABS = new Set(['agent', 'images']);
const RESERVED_IDS = new Set(['home', 'more']);
const LEGACY_SCOPES = ['read_inbox', 'approve_only', 'share_capture'];
const MAX_ENTRY_BYTES = 4096;

function listFilesRecursive(dir, predicate) {
  if (!fs.existsSync(dir)) return [];
  const results = [];
  for (const dirent of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, dirent.name);
    if (dirent.isDirectory()) {
      results.push(...listFilesRecursive(full, predicate));
    } else if (dirent.isFile() && predicate(full)) {
      results.push(full);
    }
  }
  return results.sort();
}

function getEntryFiles() {
  const dirs = fs
    .readdirSync(MOBILE_DIR, { withFileTypes: true })
    .filter((d) => d.isDirectory())
    .map((d) => d.name)
    .sort();
  const entries = [];
  for (const dir of dirs) {
    const entryPath = path.join(MOBILE_DIR, dir, 'entry.tsx');
    if (fs.existsSync(entryPath)) {
      entries.push({ folder: dir, path: entryPath });
    }
  }
  return entries;
}

function parseStringExport(source, name) {
  const single = new RegExp(`export\\s+const\\s+${name}\\s*=\\s*'([^']*)'(?:\\s+as\\s+const)?\\s*;`);
  const dbl = new RegExp(`export\\s+const\\s+${name}\\s*=\\s*"([^"]*)"(?:\\s+as\\s+const)?\\s*;`);
  const match = single.exec(source) || dbl.exec(source);
  return match ? match[1] : null;
}

describe('mobile screen entry.tsx contract', () => {
  const entries = getEntryFiles();

  it('discovers all merged mobile screen entries', () => {
    assert.ok(entries.length >= 12, `expected at least 12 entries, found ${entries.length}`);
    const folders = entries.map((e) => e.folder);
    for (const expected of [
      'agent',
      'artifacts',
      'code',
      'images',
      'library',
      'os',
      'plugins',
      'projects',
      'scheduled',
      'settings',
      'temp',
      'usage',
      'voice',
    ]) {
      assert.ok(folders.includes(expected), `missing entry.tsx for "${expected}"`);
    }
  });

  it('exports valid id, title, icon SVG path, place, and lazy Component for every entry', () => {
    for (const entry of entries) {
      const source = fs.readFileSync(entry.path, 'utf8');
      const id = parseStringExport(source, 'id');
      const title = parseStringExport(source, 'title');
      const icon = parseStringExport(source, 'icon');
      const place = parseStringExport(source, 'place');

      assert.ok(id !== null, `${entry.folder}/entry.tsx missing string export "id"`);
      assert.match(id, /^[a-z][a-z0-9-]*$/, `${entry.folder}/entry.tsx has invalid id "${id}"`);
      assert.ok(
        title !== null && title.trim().length > 0,
        `${entry.folder}/entry.tsx missing non-empty "title"`,
      );
      assert.ok(
        icon !== null && icon.trim().length > 0 && /^[MLHVCSQTAZmlhvcsqtaz0-9.,\s-]+$/.test(icon),
        `${entry.folder}/entry.tsx missing valid SVG path "icon"`,
      );
      assert.ok(
        place === 'tab' || place === 'tile',
        `${entry.folder}/entry.tsx has invalid place "${place}"`,
      );
      assert.match(
        source,
        /export\s+const\s+Component\s*=\s*lazy\s*\(\s*\(\s*\)\s*=>\s*import\s*\(/,
        `${entry.folder}/entry.tsx must export lazy Component`,
      );
    }
  });

  it('keeps ids unique, never reuses reserved ids, and restricts tab placement to agent and images', () => {
    const seen = new Map();
    const tabs = [];

    for (const entry of entries) {
      const source = fs.readFileSync(entry.path, 'utf8');
      const id = parseStringExport(source, 'id');
      const place = parseStringExport(source, 'place');

      assert.ok(!RESERVED_IDS.has(id), `${entry.folder}/entry.tsx reuses reserved id "${id}"`);
      assert.ok(
        !seen.has(id),
        `duplicate id "${id}" in "${seen.get(id)}" and "${entry.folder}"`,
      );
      seen.set(id, entry.folder);

      if (place === 'tab') {
        tabs.push(id);
        assert.ok(
          EXPECTED_TABS.has(id),
          `${entry.folder}/entry.tsx uses place "tab" with disallowed id "${id}"`,
        );
      }
    }

    assert.deepEqual(tabs.sort(), ['agent', 'images']);
  });

  it('keeps every entry.tsx lightweight (under 4 KB)', () => {
    for (const entry of entries) {
      const size = fs.statSync(entry.path).size;
      assert.ok(
        size < MAX_ENTRY_BYTES,
        `${entry.folder}/entry.tsx is ${size} bytes (limit is ${MAX_ENTRY_BYTES} bytes)`,
      );
    }
  });
});

describe('mobile, onboarding, desktop-parity, quote-side, usage-meter, and i18n UI security checks', () => {
  const scannedDirs = [
    ['mobile', MOBILE_DIR],
    ['onboarding', ONBOARDING_DIR],
    ['desktop-parity', DESKTOP_PARITY_DIR],
    ['quote-side', QUOTE_SIDE_DIR],
    ['usage-meter', USAGE_METER_DIR],
    ['i18n', I18N_DIR],
  ];
  const filesByDir = scannedDirs.map(([name, dir]) => ({
    name,
    files: listFilesRecursive(dir, (f) => f.endsWith('.ts') || f.endsWith('.tsx')),
  }));
  const sourceFiles = filesByDir.flatMap((entry) => entry.files);

  it('finds TS/TSX files in every scanned UI directory', () => {
    for (const { name, files } of filesByDir) {
      assert.ok(files.length > 0, `expected TS/TSX files to scan in "${name}"`);
    }
  });

  it('avoids dangerous HTML injection and eval( across UI modules', () => {
    assert.ok(sourceFiles.length > 0, 'expected TS/TSX files to scan');
    const forbidden = [
      { label: 'dangerouslySetInnerHTML', re: /\bdangerouslySetInnerHTML\b/ },
      { label: 'innerHTML', re: /\.innerHTML\b/ },
      { label: 'outerHTML', re: /\.outerHTML\b/ },
      { label: 'insertAdjacentHTML', re: /\.insertAdjacentHTML\b/ },
      { label: 'eval(', re: /\beval\s*\(/ },
    ];

    for (const file of sourceFiles) {
      const content = fs.readFileSync(file, 'utf8');
      const rel = path.relative(REPO_ROOT, file);
      for (const rule of forbidden) {
        assert.ok(!rule.re.test(content), `${rel} contains forbidden pattern ${rule.label}`);
      }
    }
  });

  it('keeps auth tokens out of query strings and uses relative /api/... fetch URLs', () => {
    assert.ok(sourceFiles.length > 0, 'expected TS/TSX files to scan');
    const queryTokenRe =
      /[?&](?:token|auth_token|access_token|session_token|api_key|apikey|key|bearer)=/i;
    const externalFetchRe =
      /\b(?:fetch|getJson)(?:\s*<[^>]*>)?\s*\(\s*['"`]https?:\/\//i;

    for (const file of sourceFiles) {
      const content = fs.readFileSync(file, 'utf8');
      const rel = path.relative(REPO_ROOT, file);
      // Exclude the intentional sanitizer demo fixture in OsIntegrationScreen.tsx.
      const withoutDemoFixture = content.replaceAll(
        'harness://intent/quick_ask?token=secret123',
        '',
      );
      assert.ok(
        !queryTokenRe.test(withoutDemoFixture),
        `${rel} appears to put an auth token in a query string`,
      );
      assert.ok(
        !externalFetchRe.test(content),
        `${rel} appears to call fetch/getJson with a hardcoded external http(s) URL`,
      );
    }
  });
});

describe('mobile shell iconPaths.ts contract', () => {
  it('exports non-empty valid SVG path strings for every icon key', () => {
    const keys = Object.keys(ICONS);
    assert.ok(keys.length > 0, 'expected ICONS to contain at least one icon');
    const svgPathRe = /^[MLHVCSQTAZmlhvcsqtaz0-9.,\s-]+$/;
    for (const key of keys) {
      const value = ICONS[key];
      assert.equal(typeof value, 'string', `ICONS.${key} must be a string`);
      assert.ok(value.trim().length > 0, `ICONS.${key} must be non-empty`);
      assert.match(value, svgPathRe, `ICONS.${key} contains invalid SVG path characters`);
    }
  });
});

function stripCssComments(css) {
  return css.replace(/\/\*[\s\S]*?\*\//g, '');
}

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function extractCssBlockVars(css, selector) {
  const re = new RegExp(`(?:^|[}\\s])${escapeRegExp(selector)}\\s*\\{([^}]*)\\}`);
  const matchBlock = re.exec(css);
  assert.ok(matchBlock, `theme.css missing exact selector block "${selector}"`);
  const body = matchBlock[1];
  const vars = {};
  const varRe = /(--[a-z0-9-]+)\s*:\s*([^;}\n]+?)\s*(?:;|$)/gm;
  let match;
  while ((match = varRe.exec(body)) !== null) {
    vars[match[1]] = match[2].trim();
  }
  return vars;
}

describe('mobile theme.css & WCAG AA contrast contract', () => {
  const css = stripCssComments(fs.readFileSync(THEME_CSS_PATH, 'utf8'));

  it('defines light/dark themes, reduced-motion override, and 44px touch targets', () => {
    assert.match(
      css,
      /(?:^|[}\s]):root\[data-shell='mobile'\]\s*\{/,
      'missing light theme block',
    );
    assert.match(
      css,
      /(?:^|[}\s]):root\[data-shell='mobile'\]\[data-theme='dark'\]\s*\{/,
      'missing dark theme block',
    );
    assert.match(
      css,
      /@media\s*\(\s*prefers-reduced-motion\s*:\s*reduce\s*\)/,
      'missing prefers-reduced-motion media query',
    );
    assert.match(css, /min-height\s*:\s*44px\s*[;}]/, 'missing 44px minimum touch target rule');
  });

  it('meets WCAG AA normal-text contrast (>= 4.5:1) in both light and dark themes', () => {
    const light = extractCssBlockVars(css, ":root[data-shell='mobile']");
    const dark = {
      ...light,
      ...extractCssBlockVars(css, ":root[data-shell='mobile'][data-theme='dark']"),
    };

    const textTokens = [
      '--text-primary',
      '--text-secondary',
      '--text-muted',
      '--accent-text',
      '--danger-text',
    ];
    const bgTokens = ['--bg-app', '--bg-surface'];

    for (const [themeName, vars] of [
      ['light', light],
      ['dark', dark],
    ]) {
      for (const fg of textTokens) {
        for (const bg of bgTokens) {
          assert.ok(vars[fg], `${themeName} theme missing hex var ${fg}`);
          assert.ok(vars[bg], `${themeName} theme missing hex var ${bg}`);
          assert.ok(
            meetsWcagAA(vars[fg], vars[bg]),
            `${themeName} theme fails WCAG AA for ${fg} (${vars[fg]}) on ${bg} (${vars[bg]})`,
          );
        }
      }

      const pairs = [
        ['--m-bar-text', '--m-bar'],
        ['--m-bar-on', '--m-bar-on-bg'],
        ['--m-on-accent', '--accent'],
      ];
      for (const [fg, bg] of pairs) {
        assert.ok(vars[fg], `${themeName} theme missing hex var ${fg}`);
        assert.ok(vars[bg], `${themeName} theme missing hex var ${bg}`);
        assert.ok(
          meetsWcagAA(vars[fg], vars[bg]),
          `${themeName} theme fails WCAG AA for ${fg} (${vars[fg]}) on ${bg} (${vars[bg]})`,
        );
      }
    }
  });
});

describe('mobile-shell/manifest.json contract', () => {
  it('parses as valid JSON, has non-empty entry_points, and contains no legacy scopes', () => {
    const raw = fs.readFileSync(MANIFEST_PATH, 'utf8');
    const manifest = JSON.parse(raw);

    assert.ok(manifest && typeof manifest === 'object', 'manifest must be a JSON object');
    assert.ok(
      Array.isArray(manifest.entry_points) && manifest.entry_points.length > 0,
      'manifest.entry_points must be a non-empty array',
    );
    assert.equal(manifest.security?.tokens_in_urls, false, 'tokens_in_urls must be false');

    for (const legacy of LEGACY_SCOPES) {
      assert.ok(
        !raw.includes(legacy),
        `mobile-shell/manifest.json contains fictional legacy scope "${legacy}"`,
      );
    }
  });
});
