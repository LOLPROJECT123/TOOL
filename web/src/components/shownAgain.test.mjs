// Every part of the page that asks how the two switches stand asks again when it
// is shown again, or is listed here with why it need not.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const src = fileURLToPath(new URL('..', import.meta.url));
const read = (path) => readFileSync(`${src}/${path}`, 'utf8');

/** Only asks; the file named beside it shows the answer and asks again. */
const THROUGH = {
  'components/modelDownloads.ts': 'components/ModelDownloadsPanel.tsx',
  'components/provider-balances/api.ts': 'components/provider-balances/card.ts',
};
/**
 * Read at the moment something is started, or once to pick a model, and nothing
 * from before is shown. `airplane.ts` is the switch itself, read again when the
 * page around it reads.
 */
const AT_THE_PRESS = ['components/airplane.ts', 'components/privacyLevel.ts', 'components/startModel.ts'];
/** Listen for themselves. */
const OWN = ['App.tsx', 'mobile/home/useChat.ts'];

const asks = /(fetch|fetcher|getJson(<[^(]*>)?|readEndpoint|ask(<[^(]*>)?|read)\(\s*(fetch(er)?,\s*)?'\/api\/settings\/local-only'/;

test('a page that reads the switches reads them again when shown', () => {
  const files = readdirSync(src, { recursive: true })
    .map((f) => f.replaceAll('\\', '/'))
    .filter((f) => /\.tsx?$/.test(f) && asks.test(read(f)));
  assert.ok(files.length > 10, files.join());
  assert.ok(files.includes('components/CitedSearchPanel.tsx'), 'the cited search page asks how the switches stand');
  // The bots page learns it from the list of models, not from the switches.
  assert.match(read('components/AgentHubView.tsx'), /onShownAgain\(/);
  for (const file of files) {
    if (AT_THE_PRESS.includes(file)) continue;
    if (OWN.includes(file)) assert.match(read(file), /addEventListener\('visibilitychange'/, file);
    else assert.match(read(THROUGH[file] ?? file), /onShownAgain\(/, file);
  }
});
