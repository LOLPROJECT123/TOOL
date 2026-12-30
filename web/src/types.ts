export interface CapabilityField<T> {
  value: T;
  source: string;
  confidence: 'high' | 'medium' | 'low' | 'unknown';
  timestamp: string;
  /** The checks behind this value that gave no answer, by name. */
  unanswered?: string[];
}

export interface OsInfo {
  family: string;
  name: string;
  version: string;
  kernel: string;
  arch: string;
  is_wsl2: boolean;
  topology_note: string;
}

export interface CpuInfo {
  brand: string;
  /** Both counts are 0 when the system does not say. */
  physical_cores: number;
  logical_cores: number;
  simd_features: string[];
}

export interface MemoryInfo {
  total_gb: number;
  available_gb: number;
  swap_total_gb: number;
  swap_used_gb: number;
  unified_memory: boolean;
  usable_for_models_gb: number;
}

export interface GpuDevice {
  vendor: string;
  name: string;
  vram_total_gb: number;
  vram_free_gb: number;
  /** False: the free memory was not read, and `vram_free_gb` means nothing. */
  vram_free_known?: boolean;
  unified: boolean;
  driver_version: string | null;
}

export interface StorageInfo {
  model_dir: string;
  free_gb: number;
  total_gb: number;
  disk_kind: string;
  warning: string | null;
}

export interface DetectedRuntime {
  id: string;
  name: string;
  status: 'running' | 'installed' | 'not_found';
  endpoint: string | null;
  version: string | null;
  note: string;
}

export interface DetectedLocalModel {
  id: string;
  name: string;
  source_runtime: string;
  format: string;
  /** "unknown" when nothing says. */
  quant: string;
  size_gb: number | null;
  path_or_ref: string;
  license_hint: string;
  endpoint: string | null;
}

export interface ApiProviderStatus {
  provider: string;
  display_name: string;
  configured: boolean;
  auth_source: string;
  residency_label: string;
}

export interface SystemDiscoveryReport {
  detected_at: string;
  probe_duration_ms: number;
  os: CapabilityField<OsInfo>;
  cpu: CapabilityField<CpuInfo>;
  memory: CapabilityField<MemoryInfo>;
  gpus: CapabilityField<GpuDevice[]>;
  storage: CapabilityField<StorageInfo>;
  runtimes: DetectedRuntime[];
  local_models: DetectedLocalModel[];
  api_providers: ApiProviderStatus[];
  recommendations: {
    usable_compute_gb: number;
  };
  never_auto_changed: string[];
}

export interface SessionRecord {
  id: string;
  title: string;
  workspace_id: string;
  privacy_class: string;
  model_id: string;
  provider: string;
  efficiency_mode: string;
  explanation_level: string;
  runtime_adapter: string;
  status: string;
  created_at: string;
  updated_at: string;
}

export interface GenerationMetrics {
  input_tokens: number;
  output_tokens: number;
  cached_tokens: number;
  ttft_ms: number;
  ttft_source?: string;
  cold_load_ms: number;
  tok_per_sec: number;
  /** whole_reply | estimated; absent on older replies. */
  tok_per_sec_source?: string;
  cache_hit_rate: number;
  context_used: number;
  context_limit: number;
  est_cost_usd: number;
  cost_source: string;
  residency: string;
  warm_start: boolean;
  /** Prompt tokens written to the provider cache (#68). */
  cache_write_tokens?: number;
  /** False/missing: the provider did not report cache use. */
  cache_reported?: boolean;
  /** Session chat: did this request keep the last request's prefix? */
  prefix?: PrefixReport;
}

export interface PrefixReport {
  status: 'first_request' | 'stable' | 'diverged';
  stable_messages: number;
  divergence_index?: number | null;
  reason?: 'model_changed' | 'system_changed' | 'message_changed' | 'history_shortened' | null;
  sent_messages: number;
}

export interface EventRecord {
  id: string;
  session_id: string;
  seq: number;
  ts: string;
  actor_kind: string;
  actor_id: string;
  event_type: string;
  payload: {
    text?: string;
    provider?: string;
    model?: string;
    metrics?: GenerationMetrics;
    snapshot_id?: string;
    through_seq?: number;
    // Range summary (#34)
    range_seq?: [number, number];
    blob_ids?: string[];
    digest?: string;
    tokens_before?: number;
    tokens_after?: number;
    bytes_offloaded?: number;
    verified?: boolean;
    edited?: boolean;
    edited_at?: string;
    edited_by?: string;
  };
  pinned: boolean;
  compacted: boolean;
  hash: string;
  prev_hash: string;
}

export interface UsageRecord {
  id: string;
  session_id: string;
  provider: string;
  model_id: string;
  residency: string;
  input_tokens: number;
  output_tokens: number;
  cached_tokens: number;
  ttft_ms: number;
  cold_load_ms: number;
  tok_per_sec: number;
  cache_hit_rate: number;
  context_used: number;
  context_limit: number;
  est_cost_usd: number;
  cost_source: string;
  created_at: string;
  cache_write_tokens?: number;
  cache_reported?: boolean;
  prefix_status?: PrefixReport['status'] | null;
  prefix_stable_messages?: number | null;
  prefix_divergence_index?: number | null;
  prefix_divergence_reason?: PrefixReport['reason'];
  tok_per_sec_source?: string | null;
  /** How ttft_ms was timed. Null: not recorded. */
  ttft_source?: string | null;
}

export interface RuntimeAdapterInfo {
  id: string;
  name: string;
  status: string;
  license: string;
  execution_model: string;
  description: string;
}

export interface WarmModelEntry {
  model_id: string;
  provider: string;
  loaded_at: string;
  last_used_at: string;
  cold_load_ms: number;
  prefix_kv_warm: boolean;
}
