// The Hardware view says only what the scan read.

import assert from 'node:assert/strict';
import test from 'node:test';
import { elements, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { HardwareFacts, EngineList } = await import('./HardwareFacts.tsx');

const field = (value, source = 'x', unanswered) => ({ value, source, confidence: 'high', timestamp: '', unanswered });

function report({ family = 'linux', gpus = [], source = 'cpu-fallback', unanswered, cpu = {}, memory = {}, storage = {}, models = [], runtimes = [] } = {}) {
  return {
    probe_duration_ms: 5,
    os: field({ family, name: 'An OS', arch: 'x86_64', kernel: '1', topology_note: '' }),
    cpu: field({ brand: 'A processor', physical_cores: 4, logical_cores: 8, simd_features: [], ...cpu }),
    memory: field({ total_gb: 16, available_gb: 8, usable_for_models_gb: 9, ...memory }),
    gpus: field(gpus, source, unanswered),
    storage: field({ disk_kind: 'SSD', free_gb: 100, total_gb: 200, warning: null, ...storage }),
    local_models: models,
    runtimes,
  };
}

const card = (extra) => ({ vendor: 'NVIDIA', name: 'A card', vram_total_gb: 8, vram_free_gb: 6, vram_free_known: true, unified: false, ...extra });

const screen = (discovery, failed = false) => words(mount(HardwareFacts, { discovery, failed, onOpenChat() {} }).tree);

test('a computer without a graphics card is told so, and what was asked', () => {
  const text = screen(report());
  assert.match(text, /no graphics card found/);
  assert.match(text, /TOOL found no graphics card\. On Linux, TOOL reads NVIDIA cards \(with nvidia-smi\) and AMD cards\./);
  assert.doesNotMatch(text, /could not check/);
  assert.match(screen(report({ family: 'macos' })), /Intel processor/);
  // On Windows the device list was asked too.
  const windows = screen(report({ family: 'windows', unanswered: ['nvidia-smi'] }));
  assert.match(windows, /TOOL found no graphics card\./);
  assert.doesNotMatch(windows, /may still be there/);
});

test('off Windows a silent nvidia-smi is not taken to mean there is no card', () => {
  for (const family of ['linux', 'macos']) {
    const text = screen(report({ family, unanswered: ['nvidia-smi'] }));
    assert.match(text, /nvidia-smi gave no answer \(not installed, or it failed\), so an NVIDIA card may still be there\./);
    assert.match(text, /no graphics card seen \(nvidia-smi gave no answer\)/);
    assert.doesNotMatch(text, /found no graphics card|no graphics card found/);
  }
});

test('beside an AMD card on Linux a silent nvidia-smi is one line', () => {
  const amd = { gpus: [card({ vendor: 'AMD' })], unanswered: ['nvidia-smi'] };
  const line = /nvidia-smi gave no answer \(not installed, or it failed\), so an NVIDIA card may also be there\./;
  assert.match(screen(report(amd)), line);
  assert.doesNotMatch(screen(report({ ...amd, unanswered: undefined })), line);
  assert.doesNotMatch(screen(report({ ...amd, family: 'windows' })), line);
  assert.doesNotMatch(screen(report({ ...amd, family: 'macos', gpus: [card({ vendor: 'Apple', unified: true })] })), line);
});

test('a check that got no answer is not said to have found no card', () => {
  const text = screen(report({ family: 'windows', unanswered: ['nvidia-smi', 'windows-device-list'] }));
  assert.match(text, /graphics card: could not check/);
  assert.match(text, /TOOL could not check for a graphics card/);
  assert.doesNotMatch(text, /found no graphics card|no graphics card found/);
});

test('a card shows its memory, and free memory that was not read is unknown', () => {
  assert.match(screen(report({ gpus: [card()], source: 'nvidia-smi' })), /NameA cardMakerNVIDIAGraphics memory \(free \/ total\)6 \/ 8 GB/);
  const unread = screen(report({ gpus: [card({ vram_free_gb: 0, vram_free_known: false })], source: 'nvidia-smi' }));
  assert.match(unread, /Unknown \/ 8 GB/);
  assert.doesNotMatch(unread, /0 \/ 8 GB/);
  const windows = screen(report({ gpus: [card({ vram_free_gb: 0, vram_free_known: false })], source: 'windows-cim' }));
  assert.match(windows, /4 GB at most/);
  assert.match(screen(report({ gpus: [card({ vendor: 'Apple', unified: true })] })), /shared with the computer’s memory/);
});

test('sizes that were not read are unknown, never 0', () => {
  const text = screen(report({ memory: { total_gb: 0, available_gb: 0, usable_for_models_gb: 0 }, storage: { free_gb: 0, total_gb: 0, disk_kind: 'Unknown' } }));
  assert.match(text, /memory: unknown/);
  assert.match(screen(report({ cpu: { physical_cores: 0, logical_cores: 0 } })), /Coresunknown physical, unknown logical/);
  assert.match(screen(report({ cpu: { physical_cores: 0 } })), /Coresunknown physical, 8 logical/);
  assert.match(text, /Memoryunknown/);
  assert.match(text, /Memory free nowunknown/);
  assert.match(text, /Memory for models \(estimate\)unknown/);
  assert.match(text, /Disk typeunknownDisk free for modelsunknown/);
  assert.doesNotMatch(text, /(^|[^\d.])0 GB/);
});

test('a model says unknown for what nothing told', () => {
  const model = (id, quant, size_gb) => ({ id, name: id, source_runtime: 'ollama', quant, size_gb });
  const text = words(mount(EngineList, { discovery: report({ models: [model('a', 'unknown', null), model('b', 'Q8_0', 1.5), model('c', 'unknown', 0)] }) }).tree);
  assert.match(text, /a \(ollama\)quantization unknown · size unknown/);
  assert.match(text, /b \(ollama\)Q8_0 · 1\.5 GB/);
  assert.match(text, /c \(ollama\)quantization unknown · under 0\.01 GB/);
});

test('an engine shows its state in words with the gateway’s note', () => {
  const runtimes = [
    { id: 'ollama', name: 'Ollama', status: 'not_found', note: 'Its official site is ollama.com.' },
    { id: 'llamacpp', name: 'llama.cpp', status: 'installed', note: '' },
  ];
  const text = words(mount(EngineList, { discovery: report({ runtimes }) }).tree);
  assert.match(text, /OllamaNot foundIts official site is ollama\.com\./);
  assert.match(text, /llama\.cppInstalled/);
});

test('a scan that could not be loaded is said so', () => {
  assert.match(screen(null), /^Looking at this computer/);
  assert.match(screen(null, true), /could not look at this computer/);
  assert.match(screen(report(), true), /The last scan failed/);
  assert.doesNotMatch(screen(report()), /last scan failed/);
});

test('the chat button is a button', () => {
  let opened = 0;
  const tree = mount(HardwareFacts, { discovery: report(), failed: false, onOpenChat: () => opened++ }).tree;
  elements(tree).find((e) => e.type === 'button' && words(e) === 'Open Chat').props.onClick();
  assert.equal(opened, 1);
});
