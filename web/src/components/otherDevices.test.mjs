import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');

// Only this view's part of the shared file.
const file = read('./Phases4to9Views.tsx');
const start = file.indexOf('export function FleetAndServicesView');
const end = file.indexOf('export function', start + 1);
const view = file.slice(start, end).replaceAll('&apos;', "'");

describe('Other devices page', () => {
  it('says that no other computer is linked and where phones are', () => {
    assert.ok(start >= 0 && end > start);
    assert.ok(view.includes("No other computer is linked. TOOL can't link to your other computers yet."));
    assert.ok(view.includes('Paired phones are listed in the Terminal tab, under Needs you; you can remove one there.'));
  });

  it('has no button, asks the gateway for nothing and names no sample', () => {
    assert.doesNotMatch(view, /<button|onClick|fetch\(/);
    assert.doesNotMatch(view, /Jellyfin|Plex|Home Assistant|Immich|Pi-hole|Mac Helper|Primary Host|qwen/i);
  });

  it('is named the same in the sidebar and the top bar', () => {
    const app = read('../App.tsx');
    assert.ok(app.includes("['fleet','⬔','Other devices',''],"));
    assert.ok(app.includes("{tab === 'fleet' && 'Other devices'}"));
    assert.ok(!app.includes('Fleet & Remote'));
  });

  it('points at a tab and panel that exist', () => {
    assert.ok(read('../App.tsx').includes("['terminal','>_','Terminal',"));
    const panel = read('./NeedsYouInboxPanel.tsx');
    assert.ok(panel.includes('>Needs you</h3>'));
    // The phone list, its Remove button, and both of them on screen.
    assert.ok(panel.includes('{phones.map((p) => ('));
    assert.match(panel, /onClick=\{\(\) => remove\(p\)\}>\s*Remove\s*<\/button>/);
    assert.ok(panel.includes('<PhonesSection />'));
    assert.ok(read('./Phase3Views.tsx').includes('<NeedsYouInboxPanel />'));
  });
});
