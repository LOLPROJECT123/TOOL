import React, { useEffect, useState } from 'react';

interface CatalogFitEstimate {
  quant: string;
  kv_cache_type: string;
  context_tokens: number;
  weights_gb: number;
  kv_gb: number;
  overhead_gb: number;
  total_gb: number;
  fits_vram: boolean;
  headroom_gb: number;
  fit_status: 'fits' | 'tight' | 'too_large';
  est_decode_tok_s: number;
  fit_source: 'vendor_reported' | 'measured' | 'estimated';
}

interface CatalogV2Entry {
  id: string;
  display_name: string;
  family: string;
  role: string;
  params_b: number;
  active_params_b: number;
  license_spdx: string;
  license_tier: 'permissive' | 'community' | 'custom' | 'non_commercial' | 'leak_blocked';
  blocked_by_default: boolean;
  block_reason: string | null;
  pinned_revision: string;
  checksum_verified: boolean;
  metadata_status: string;
  benchmark_source: 'vendor_reported' | 'measured' | 'estimated';
  claimed_tok_s: number | null;
  notes: string;
  fit: CatalogFitEstimate;
}

interface AutotunePlanSummary {
  recommended_engine: string;
  recommended_model_id: string;
  quant: string;
  kv_cache_type: string;
  context_tokens: number;
  engine_flags: string[];
  est_decode_tok_s: number;
  speed_label: 'vendor_reported' | 'measured' | 'estimated';
  plain_language_summary: string;
  placement: {
    mode: string;
    oom_safe: boolean;
    vram_budget_gb: number;
  };
}

export const CatalogV2Panel: React.FC = () => {
  const [entries, setEntries] = useState<CatalogV2Entry[]>([]);
  const [usableVram, setUsableVram] = useState<number>(0);
  const [showBlocked, setShowBlocked] = useState(false);
  const [quant, setQuant] = useState('Q4_K_M');
  const [autotune, setAutotune] = useState<AutotunePlanSummary | null>(null);

  const load = async (incBlocked = showBlocked, q = quant) => {
    try {
      const [res, tuneRes] = await Promise.all([
        fetch(
          `/api/catalog/v2?include_blocked=${incBlocked ? 'true' : 'false'}&quant=${encodeURIComponent(q)}`,
        ),
        fetch('/api/autotune'),
      ]);
      if (res.ok) {
        const d = await res.json();
        setUsableVram(d.usable_vram_gb ?? 0);
        setEntries(d.entries ?? []);
      }
      if (tuneRes.ok) {
        const t = await tuneRes.json();
        setAutotune(t.plan ?? null);
      }
    } catch {
      // gateway offline
    }
  };

  useEffect(() => {
    load(showBlocked, quant);
  }, [showBlocked, quant]);

  const tierLabel = (tier: CatalogV2Entry['license_tier']) => {
    switch (tier) {
      case 'permissive':
        return 'Permissive';
      case 'community':
        return 'Community';
      case 'custom':
        return 'Custom (blocked)';
      case 'non_commercial':
        return 'NC (blocked)';
      case 'leak_blocked':
        return 'Leak-blocked';
    }
  };

  return (
    <div className="card" style={{ marginBottom: 16 }}>
      <div className="card-header">
        <div>
          <h3 className="card-title">Local Model Catalog v2 (License-Gated &amp; Honest Fit)</h3>
          <p className="muted" style={{ margin: '4px 0 0' }}>
            NC, Custom, and Leak-flagged artifacts are blocked by default. Memory fit = weights + KV + overhead against{' '}
            <strong>{usableVram.toFixed(1)} GB</strong> usable compute memory.
          </p>
        </div>
        <div className="control-group">
          <select
            className="select-pill"
            aria-label="Catalog quantization"
            value={quant}
            onChange={(e) => setQuant(e.target.value)}
          >
            <option value="Q4_K_M">Q4_K_M</option>
            <option value="Q5_K_M">Q5_K_M</option>
            <option value="Q8_0">Q8_0</option>
          </select>
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 12 }}>
            <input
              type="checkbox"
              checked={showBlocked}
              onChange={(e) => setShowBlocked(e.target.checked)}
            />
            Show blocked (NC / Custom / Leak)
          </label>
        </div>
      </div>

      {autotune && (
        <div
          style={{
            marginBottom: 12,
            padding: '10px 12px',
            borderRadius: 8,
            border: '1px solid var(--border, #2a2f3a)',
            background: autotune.placement.oom_safe ? 'rgba(34,197,94,0.08)' : 'rgba(239,68,68,0.12)',
            fontSize: 12,
          }}
        >
          <div>
            <strong>Autotuner ({autotune.speed_label}):</strong> {autotune.plain_language_summary}
          </div>
          {autotune.engine_flags.length > 0 && (
            <div className="muted" style={{ marginTop: 4, fontFamily: 'monospace' }}>
              Flags: {autotune.engine_flags.join(' ')}
            </div>
          )}
        </div>
      )}

      <div style={{ overflowX: 'auto' }}>
        <table className="data-table">
          <thead>
            <tr>
              <th>Model</th>
              <th>License Tier</th>
              <th>Pin / SHA-256</th>
              <th>Memory Fit (Weights + KV + Overhead)</th>
              <th>Speed</th>
            </tr>
          </thead>
          <tbody>
            {entries.map((e) => (
              <tr key={e.id} style={e.blocked_by_default ? { opacity: 0.65 } : undefined}>
                <td>
                  <strong>{e.display_name}</strong>
                  <div className="muted" style={{ fontSize: 11 }}>
                    {e.role} · {e.params_b}B{e.active_params_b !== e.params_b ? ` (${e.active_params_b}B active)` : ''}
                  </div>
                </td>
                <td>
                  <span className={`badge ${e.blocked_by_default ? 'danger' : 'local'}`}>
                    {tierLabel(e.license_tier)}
                  </span>
                  <div className="muted" style={{ fontSize: 11 }}>{e.license_spdx}</div>
                </td>
                <td className="mono" style={{ fontSize: 11 }}>
                  {e.checksum_verified ? 'pinned + SHA-256' : 'unpinned (no SHA-256)'}
                  <div className="muted" style={{ fontSize: 10 }}>{e.metadata_status}</div>
                </td>
                <td className="mono" style={{ fontSize: 12 }}>
                  {e.fit.weights_gb} + {e.fit.kv_gb} + {e.fit.overhead_gb} ={' '}
                  <strong>{e.fit.total_gb} GB</strong>{' '}
                  <span className={`badge ${e.fit.fits_vram ? 'local' : 'danger'}`}>
                    {e.fit.fit_status}
                  </span>
                </td>
                <td className="mono" style={{ fontSize: 12 }}>
                  ~{e.fit.est_decode_tok_s} tok/s ({e.fit.fit_source})
                  {e.claimed_tok_s !== null && (
                    <div className="muted" style={{ fontSize: 11 }}>
                      claim: {e.claimed_tok_s} tok/s ({e.benchmark_source})
                    </div>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
};
