import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const appSource = readFileSync(resolve(here, '../App.tsx'), 'utf8');
const usageMeterDoc = readFileSync(resolve(here, '../../../docs/usage-meter.md'), 'utf8');

test('desktop App.tsx imports and mounts AutoCompactNotices and AutoCompactPanel', () => {
  assert.match(
    appSource,
    /import\s*\{\s*AutoCompactNotices,\s*AutoCompactPanel\s*\}\s*from\s*['"]\.\/components\/autocompact\/AutoCompactPanel['"]/,
    'App.tsx must import AutoCompactNotices and AutoCompactPanel',
  );

  assert.match(
    appSource,
    /\{!autoCompactOpen && <AutoCompactNotices active=\{tab === 'chat'\} \/>\}/,
    'App.tsx must unmount AutoCompactNotices while the panel is open and keep it active on the chat tab otherwise',
  );

  assert.match(
    appSource,
    /<AutoCompactPanel[\s\S]*?key=\{activeSessionId\}[\s\S]*?sid=\{activeSessionId\}[\s\S]*?chatName=\{[\s\S]*?\}[\s\S]*?provider=\{\(auto\.unknown && !pinModel\) \|\| pinUnread \? undefined : autoOn \? pickHere\?\.provider : selectedModel\.provider\}[\s\S]*?modelId=\{\(auto\.unknown && !pinModel\) \|\| pinUnread \? undefined : autoOn \? pickHere\?\.model_id : selectedModel\.model_id\}\s*endpoint=\{autoOn \? pickHere\?\.endpoint : selectedModel\.endpoint\}\s*\/>/,
    'App.tsx must mount AutoCompactPanel with key={activeSessionId}, sid, chatName, and undefined provider/modelId when chat model is unknown',
  );
});

test('desktop App.tsx wires Auto-compact toggle, reset on session/tab change, and Escape/Close dismissal', () => {
  assert.match(
    appSource,
    /const \[autoCompactOpen, setAutoCompactOpen\] = useState\(false\);/,
    'App.tsx must track autoCompactOpen state',
  );
  assert.match(
    appSource,
    /useEffect\(\(\) => \{\s*setAutoCompactOpen\(false\);\s*\}, \[activeSessionId, tab\]\);/,
    'App.tsx must close autoCompactOpen when activeSessionId or tab changes',
  );
  assert.match(
    appSource,
    /if \(e\.defaultPrevented\) return;[\s\S]*?e\.key === 'Escape'[\s\S]*?setAutoCompactOpen\(false\)/,
    'App.tsx must respect e.defaultPrevented before closing the Auto-compact panel on Escape',
  );
  assert.match(
    appSource,
    /Auto-compact/,
    'App.tsx must expose an Auto-compact toggle button',
  );
  assert.match(
    appSource,
    /aria-expanded=\{autoCompactOpen\}/,
    'Auto-compact toggle button must expose aria-expanded',
  );
  assert.match(
    appSource,
    /onClick=\{\(\) => setAutoCompactOpen\(false\)\}/,
    'Auto-compact panel must have a Close button',
  );
});

test('docs/usage-meter.md reflects desktop wiring for meter and auto-compact components', () => {
  assert.doesNotMatch(
    usageMeterDoc,
    /not wired to them yet/i,
    'docs/usage-meter.md must not claim desktop is unwired',
  );
  assert.match(usageMeterDoc, /DesktopMeter/, 'docs/usage-meter.md should mention DesktopMeter');
  assert.match(usageMeterDoc, /UsageMeterStrip/, 'docs/usage-meter.md should mention UsageMeterStrip');
  assert.match(usageMeterDoc, /AutoCompactPanel/, 'docs/usage-meter.md should mention AutoCompactPanel');
  assert.match(usageMeterDoc, /AutoCompactNotices/, 'docs/usage-meter.md should mention AutoCompactNotices');
});
