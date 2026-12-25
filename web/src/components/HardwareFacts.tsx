// What the Hardware view says about this computer. It shows what the gateway's
// scan read; what was not read is said to be unknown.
// Helpers are plain functions, not components, so a test sees their words.

import type { DetectedLocalModel, GpuDevice, SystemDiscoveryReport } from '../types';
import { gpuMemory } from './meterText';
import './HardwareFacts.css';

interface Props {
  discovery: SystemDiscoveryReport | null;
  /** The last scan could not be loaded. */
  failed: boolean;
  onOpenChat: () => void;
}

const known = (gb: number) => (gb > 0 ? `${gb} GB` : 'unknown');
const count = (n: number) => (n > 0 ? String(n) : 'unknown');

const silent = (discovery: SystemDiscoveryReport, check: string) => discovery.gpus.unanswered?.includes(check) ?? false;

/** The Windows device list is the last thing asked there. */
const couldNotCheck = (discovery: SystemDiscoveryReport) => silent(discovery, 'windows-device-list');

/** Off Windows nothing else is asked about an NVIDIA card. */
const nvidiaUnasked = (discovery: SystemDiscoveryReport) =>
  discovery.os.value.family !== 'windows' && silent(discovery, 'nvidia-smi');

function cards(discovery: SystemDiscoveryReport) {
  const { value } = discovery.gpus;
  if (value.length > 0) return `graphics cards: ${value.length}`;
  if (couldNotCheck(discovery)) return 'graphics card: could not check';
  return nvidiaUnasked(discovery) ? 'no graphics card seen (nvidia-smi gave no answer)' : 'no graphics card found';
}

function row(label: string, value: string) {
  return (
    <div className="kv-row" key={label}>
      <span className="kv-key">{label}</span>
      <span className="kv-val">{value}</span>
    </div>
  );
}

const note = (text: string) => <p className="hardware-note">{text}</p>;

function noCard(discovery: SystemDiscoveryReport) {
  const { family } = discovery.os.value;
  if (couldNotCheck(discovery)) {
    return note(
      'TOOL could not check for a graphics card: neither nvidia-smi nor Windows’ device list answered. A card may be there. Press Rescan to try again.',
    );
  }
  const reads =
    family === 'linux'
      ? 'On Linux, TOOL reads NVIDIA cards (with nvidia-smi) and AMD cards. It does not read other cards.'
      : family === 'macos'
        ? 'On a Mac with an Intel processor, TOOL reads NVIDIA cards only.'
        : 'TOOL asked nvidia-smi and Windows’ device list.';
  if (nvidiaUnasked(discovery)) {
    return note(`nvidia-smi gave no answer (not installed, or it failed), so an NVIDIA card may still be there. ${reads}`);
  }
  return note(`TOOL found no graphics card. ${reads}`);
}

/** An AMD card was read on Linux, so a silent nvidia-smi says nothing about a second card. */
const nvidiaBesideAmd = (discovery: SystemDiscoveryReport) =>
  discovery.os.value.family === 'linux' &&
  discovery.gpus.value.some((g) => g.vendor === 'AMD') &&
  silent(discovery, 'nvidia-smi');

function card(g: GpuDevice, i: number) {
  const shared = g.unified && g.vendor === 'Apple';
  const free = g.vram_free_known === false ? undefined : g.vram_free_gb;
  return (
    <div className="kv-list hardware-card" key={i}>
      {row('Name', g.name)}
      {row('Maker', g.vendor === 'Unknown' ? 'unknown' : g.vendor)}
      {shared ? row('Graphics memory', 'shared with the computer’s memory') : row('Graphics memory (free / total)', gpuMemory({ ...g, vram_free_gb: free }))}
    </div>
  );
}

export function HardwareFacts({ discovery, failed, onOpenChat }: Props) {
  if (!discovery) {
    return (
      <div className="card" role={failed ? 'alert' : 'status'}>
        {failed
          ? 'TOOL could not look at this computer. Check that TOOL is running, then press Rescan.'
          : 'Looking at this computer…'}
      </div>
    );
  }
  const os = discovery.os.value;
  const cpu = discovery.cpu.value;
  const memory = discovery.memory.value;
  const storage = discovery.storage.value;
  const gpus = discovery.gpus;
  return (
    <>
      {failed && (
        <div className="card" role="alert">
          The last scan failed. What you see is from an earlier one.
        </div>
      )}
      <section className="summary-banner">
        <div>
          <h2>What TOOL found on this computer ({discovery.probe_duration_ms} ms)</h2>
          <p>
            {os.name} ({os.arch}), memory: {known(memory.total_gb)}, {cards(discovery)}, local models: {discovery.local_models.length}.
          </p>
        </div>
        <button type="button" className="btn primary" onClick={onOpenChat}>
          Open Chat
        </button>
      </section>

      <div className="grid-2">
        <div className="card">
          <div className="card-header">
            <h3 className="card-title">Operating system</h3>
          </div>
          <div className="kv-list">
            {row('System', os.name)}
            {row('Family / processor type', `${os.family} / ${os.arch}`)}
            {row('Kernel', os.kernel)}
          </div>
          {os.topology_note && note(os.topology_note)}
        </div>

        <div className="card">
          <div className="card-header">
            <h3 className="card-title">Processor, memory and disk</h3>
          </div>
          <div className="kv-list">
            {row('Processor', cpu.brand)}
            {row('Cores', `${count(cpu.physical_cores)} physical, ${count(cpu.logical_cores)} logical`)}
            {row('Processor features', cpu.simd_features.join(', ') || 'none of those TOOL looks for')}
            {row('Memory', known(memory.total_gb))}
            {row('Memory free now', memory.total_gb > 0 ? `${memory.available_gb} GB` : 'unknown')}
            {row('Memory for models (estimate)', known(memory.usable_for_models_gb))}
            {row('Disk type', storage.disk_kind === 'HDD' ? 'spinning disk' : storage.disk_kind === 'SSD' ? 'SSD' : 'unknown')}
            {row('Disk free for models', storage.total_gb > 0 ? `${storage.free_gb} of ${storage.total_gb} GB` : 'unknown')}
          </div>
          {storage.warning && note(storage.warning)}
        </div>
      </div>

      <div className="card hardware-graphics">
        <div className="card-header">
          <h3 className="card-title">Graphics</h3>
        </div>
        {gpus.value.length === 0 ? noCard(discovery) : gpus.value.map(card)}
        {nvidiaBesideAmd(discovery) && note('nvidia-smi gave no answer (not installed, or it failed), so an NVIDIA card may also be there.')}
        {gpus.value.length > 0 &&
          gpus.source.includes('windows-cim') &&
          note('This comes from Windows’ device list. It does not say how much memory is free, and it can report less than a card has (4 GB at most).')}
      </div>
    </>
  );
}

const STATUS = { running: 'Running', installed: 'Installed', not_found: 'Not found' } as const;

const modelFacts = (m: DetectedLocalModel) => {
  const quant = m.quant === 'unknown' ? 'quantization unknown' : m.quant;
  const size = m.size_gb == null ? 'size unknown' : m.size_gb > 0 ? `${m.size_gb} GB` : 'under 0.01 GB';
  return `${quant} · ${size}`;
};

/** The engines the scan looked for and the models it found. */
export function EngineList({ discovery }: { discovery: SystemDiscoveryReport }) {
  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Engines and local models</h3>
        <span className="badge">{discovery.local_models.length} model(s)</span>
      </div>
      <ul className="hardware-engines">
        {discovery.runtimes.map((rt) => (
          <li key={rt.id}>
            <div className="hardware-engine">
              <strong>{rt.name}</strong>
              <span className={`badge ${rt.status === 'running' ? 'local' : ''}`}>{STATUS[rt.status] ?? 'Unknown'}</span>
            </div>
            {note(rt.note)}
          </li>
        ))}
      </ul>
      {discovery.local_models.length > 0 && (
        <div style={{ marginTop: 12 }}>
          <div className="section-label" style={{ paddingLeft: 0 }}>Models found</div>
          {discovery.local_models.map((m) => (
            <div className="kv-row" key={m.id}>
              <span>
                {m.name} ({m.source_runtime})
              </span>
              <span className="kv-val">{modelFacts(m)}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
