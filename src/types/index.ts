// PrismOS-AI — Type Definitions

export interface Agent {
  id: string;
  name: string;
  role: string;
  status: "Idle" | "Processing" | "Waiting" | "Error";
  description: string;
}

// ─── Live Agent Activity Event (Phase 2 — Collaborative Agents) ────────────────

/** Real-time event emitted from the Rust backend during LangGraph workflow execution */
export interface AgentActivity {
  agent: string;
  action: string;
  /** "started" | "thinking" | "completed" */
  status: string;
  /** "orchestrate" | "analyze" | "debate" | "review" | "vote" | "execute" */
  phase: string;
}

export interface SpectrumNode {
  id: string;
  label: string;
  content: string;
  node_type: string;
  layer: string;        // core | context | ephemeral
  access_count: number;
  last_accessed: string;
  created_at: string;
  updated_at: string;
  connections: string[];
}

export interface SpectrumEdge {
  id: string;
  source_id: string;
  target_id: string;
  relation: string;
  weight: number;
  momentum: number;
  reinforcements: number;
  last_reinforced: string;
  created_at: string;
}

export interface GraphStats {
  nodes: number;
  edges: number;
}

export interface GraphMetrics {
  node_count: number;
  edge_count: number;
  avg_edge_weight: number;
  strongest_edge_weight: number;
  facet_distribution: Record<string, number>;
  most_connected_node: string | null;
  graph_density: number;
}

export interface GraphSnapshot {
  nodes: SpectrumNode[];
  edges: SpectrumEdge[];
  stats: GraphMetrics;
}

export interface IntentQueryResult {
  node: SpectrumNode;
  relevance_score: number;
  path_strength: number;
  temporal_boost: number;
}

export interface AnticipatedNeed {
  suggestion: string;
  facet: string;
  confidence: number;
  related_nodes: string[];
  reasoning: string;
}

// ─── Proactive Suggestions (Phase 3 — Proactive Spectrum Graph) ────────────

/** A rich proactive suggestion card returned from the Spectrum Graph engine */
export interface ProactiveSuggestion {
  id: string;
  /** Short human-readable description of what was detected */
  text: string;
  /** Full intent string sent when the user clicks the card */
  action_intent: string;
  /** Emoji icon for the card */
  icon: string;
  /** Category: "momentum" | "patterns" | "connections" | "habits" */
  category: string;
  /** 0.0–1.0 confidence score */
  confidence: number;
}

export interface RefractiveResult {
  response: string;
  /** True when the model stopped at its output-token ceiling (done_reason == "length"). */
  truncated?: boolean;
  intent: ParsedIntent;
  agent_used: string;
  /** Model that actually produced the answer after routing (backend-reported). */
  model_used?: string;
  context_nodes: string[];
  edges_reinforced: string[];
  anticipations: string[];
  processing_time_ms: number;
  npu_accelerated: boolean;
  collaboration?: CollaborationSummary;
  conversation_id?: string;
  // Intent Transparency
  query_type?: string;
  natural_band?: string;
  applied_band?: string;
  domain_detected?: string;
}

// ─── LangGraph Multi-Agent Collaboration Types ─────────────────────────────────

export interface CollaborationSummary {
  session_id: string;
  phase: string;
  pipeline_trace: TraceSummary[];
  consensus_approved: boolean;
  consensus_summary: string;
  vote_count: number;
  approve_count: number;
  reject_count: number;
  message_count: number;
  debate: DebateSummary | null;
}

export interface TraceSummary {
  agent: string;
  action: string;
  status: string;
}

// ─── LangGraph Workflow & Debate Types ─────────────────────────────────────────

export interface WorkflowSummary {
  workflow_id: string;
  status: string;
  current_node: string;
  transitions: TransitionSummary[];
  debate_summary: DebateSummary | null;
  consensus_approved: boolean;
  consensus_summary: string;
  vote_count: number;
  approve_count: number;
  reject_count: number;
  message_count: number;
  total_arguments: number;
  agreement_score: number;
}

export interface TransitionSummary {
  from: string;
  to: string;
  label: string;
  duration_ms: number;
}

export interface DebateSummary {
  rounds: number;
  total_arguments: number;
  positions: number;
  challenges: number;
  rebuttals: number;
  supports: number;
  agreement_score: number;
  resolved: boolean;
  arguments: ArgumentSummary[];
}

export interface ArgumentSummary {
  agent: string;
  argument_type: string;
  target: string | null;
  content: string;
  confidence: number;
}

export interface StateGraphNode {
  id: string;
  node_type: string;
  agent: string | null;
  description: string;
}

export interface StateGraphEdge {
  from: string;
  to: string;
  condition: string | null;
  label: string;
}

export interface StateGraph {
  id: string;
  name: string;
  nodes: StateGraphNode[];
  edges: StateGraphEdge[];
  entry_node: string;
}

export interface ParsedIntent {
  raw: string;
  intent_type: string;
  entities: string[];
  confidence: number;
}

export interface OllamaModel {
  name: string;
  size?: number;
  modified_at?: string;
}

/** One earlier turn of the conversation, sent with an ordinary chat message
 *  as short-term memory (see src/lib/chatHistory.ts). */
export interface ChatTurn {
  role: "user" | "assistant";
  content: string;
}

export interface Message {
  id: string;
  role: "user" | "ai" | "system";
  content: string;
  timestamp: Date;
  agent?: string;
  /** Whether the AI response was truncated because it hit the token limit */
  truncated?: boolean;
  /** User feedback: 'good' (👍) or 'bad' (👎) */
  feedback?: "good" | "bad";
  /** Context node IDs used for this response (for feedback linkage) */
  contextNodes?: string[];
  /** Conversation ID from Spectrum Graph (for feedback linkage) */
  conversationId?: string;
  /** Original user question that triggered this response */
  userQuestion?: string;
  /** Refraction alternative — a different perspective on the same question */
  refractionAlternative?: RefractionAlternative;
  /** Intent transparency — what the system detected about this message */
  transparency?: IntentTransparency;
  /** Generated file (Word/PowerPoint) attached to this response */
  attachment?: GeneratedAttachment;
  /** Project review awaiting approval (Gate 1) — renders Approve/Decline card */
  reviewRequest?: ReviewRequest;
  /** Locally signed provenance record for this answer (opt-in Setting) */
  receipt?: AnswerReceipt;
  /** Contradictions between the attached document and existing knowledge (opt-in Setting) */
  conflicts?: DriftReport;
}

/** One confirmed disagreement between new text and an existing graph node. */
export interface KnowledgeConflict {
  new_node_id: string;
  new_excerpt: string;
  existing_node_id: string;
  existing_label: string;
  existing_excerpt: string;
  similarity: number;
  claim_new: string;
  claim_existing: string;
  explanation: string;
  confidence: number;
  edge_recorded: boolean;
}

export interface DriftReport {
  source: string;
  chunks_checked: number;
  candidates_considered: number;
  judgements: number;
  conflicts: KnowledgeConflict[];
  skipped_reason: string | null;
}

/** A locally signed record of what produced an answer. Digests only — never content. */
export interface AnswerReceipt {
  version: number;
  id: string;
  issued_at: string;
  question_sha256: string;
  answer_sha256: string;
  answer_chars: number;
  model: string;
  agent: string;
  context_node_ids: string[];
  sources: string[];
  key_fingerprint: string;
  audit_index: number;
  audit_hash: string;
  /** Hex HMAC-SHA256 over the canonical receipt body, keyed by this device's enclave key. */
  signature: string;
}

export interface ReceiptVerification {
  valid: boolean;
  receipt_found: boolean;
  signature_valid: boolean;
  key_matches_device: boolean;
  audit_entry_found: boolean;
  audit_hash_matches: boolean;
  answer_matches: boolean | null;
  message: string;
  receipt: AnswerReceipt | null;
}

/** A pending project-review scan shown for human approval */
export interface ReviewRequest {
  scanId: string;
  root: string;
  projectName: string;
  totalFiles: number;
  candidateFiles: number;
  totalCandidateBytes: number;
  llmFiles: number;
  skippedDirs: string[];
  topExtensions: [string, number][];
  truncated: boolean;
  status: "pending" | "approved" | "declined";
}

/** A file generated locally and saved to disk (docx, pptx, html, csv, json, …) */
export interface GeneratedAttachment {
  path: string;
  filename: string;
  kind: string;
}

/** A multi-file web-app project generated locally and saved to disk */
export interface GeneratedAppInfo {
  dir: string;
  entry_path: string;
  name: string;
  files: string[];
}

export interface RefractionAlternative {
  band: string;
  band_label: string;
  band_emoji: string;
  response: string;
}

/** Cognitive profile — how the AI adapts to your thinking style */
export interface CognitiveProfile {
  depth: number;
  creativity: number;
  formality: number;
  technical_level: number;
  example_preference: number;
  interaction_count: number;
  last_updated: string;
}

export interface AppSettings {
  ollamaUrl: string;
  defaultModel: string;
  theme: "dark" | "light";
  maxTokens: number;
  voiceInputEnabled: boolean;
  voiceOutputEnabled: boolean;
  emailSummaryEnabled: boolean;
  webResearchEnabled: boolean;
  calendarEnabled: boolean;
  financeEnabled: boolean;
  /** Sign every answer with a local, verifiable provenance receipt. */
  answerReceiptsEnabled: boolean;
  /** After indexing a document, check it against existing knowledge for contradictions. */
  driftAlertsEnabled: boolean;
  defaultView: string;
}

export interface Prism {
  id: string;
  name: string;
  status: string;
  created_at: string;
  checkpoints: Checkpoint[];
  side_effects: SideEffect[];
  action_log: SignedAction[];
  agent_id: string;
  wasm_config: WasmIsolationConfig | null;
}

export interface WasmIsolationConfig {
  max_memory_pages: number;
  max_fuel: number;
  max_execution_time_ms: number;
  risk_tier: number;
}

export interface Checkpoint {
  id: string;
  prism_id: string;
  state_hash: string;
  created_at: string;
}

export interface SideEffect {
  effect_type: string;
  description: string;
  reversible: boolean;
}

export interface SignedAction {
  action_id: string;
  agent_id: string;
  action: string;
  operation: string;
  risk_tier: number;
  hmac_signature: string;
  timestamp: string;
  verdict: "Approved" | "Denied" | "RolledBack";
}

export interface PrismResult {
  success: boolean;
  output: string;
  side_effects: SideEffect[];
  sandbox_protected: boolean;
  action_signature: string;
  rollback_explanation: string | null;
  wasm_isolated: boolean;
  wasm_fuel_consumed: number | null;
  wasm_memory_limit_bytes: number | null;
}

export interface SandboxVerdict {
  allowed: boolean;
  operation: string | null;
  risk_tier: number;
  signature: string;
  explanation: string;
}

export interface YouPortPackage {
  id: string;
  created_at: string;
  payload: string;
  checksum: string;
  version: string;
  format: string;
}

// ─── You-Port Encrypted Handoff Types ──────────────────────────────────────────

export interface HandoffResult {
  success: boolean;
  message: string;
  nodes_count: number;
  edges_count: number;
  timestamp: string;
}

export interface AgentState {
  agent_id: string;
  agent_name: string;
  status: string;
  last_active: string | null;
}

// ─── Graph Merge/Diff Types (Multi-Device Sync) ───────────

export interface MergeConflict {
  entity_type: string;
  entity_id: string;
  field: string;
  local_value: string;
  remote_value: string;
  resolution: string;
  resolved_value: string;
}

export interface MergeDiff {
  nodes_only_local: number;
  nodes_only_remote: number;
  nodes_both: number;
  nodes_conflicted: number;
  edges_only_local: number;
  edges_only_remote: number;
  edges_both: number;
  edges_conflicted: number;
  conflicts: MergeConflict[];
}

export interface MergeResult {
  success: boolean;
  strategy: string;
  nodes_added: number;
  nodes_updated: number;
  nodes_skipped: number;
  edges_added: number;
  edges_updated: number;
  edges_skipped: number;
  conflicts_resolved: number;
  diff: MergeDiff;
  message: string;
}

export interface CrossDeviceMergeResult {
  success: boolean;
  message: string;
  merge_result: MergeResult;
  source_device: string;
  source_timestamp: string;
}

// ─── New Feature Types ─────────────────────────────────────

/** Intent Transparency — what the system detected about a user message */
export interface IntentTransparency {
  query_type: string;
  natural_band: string;
  applied_band: string;
  context_nodes_used: number;
  model_used: string;
  domain_detected: string;
}

/** Cognitive Drift — weekly profile change tracking */
export interface CognitiveDrift {
  current: CognitiveProfile;
  previous: CognitiveProfile | null;
  deltas: CognitiveDeltaSet;
  summary: string;
  weeks_compared: number;
}

export interface CognitiveDeltaSet {
  depth: number;
  creativity: number;
  formality: number;
  technical_level: number;
  example_preference: number;
}

/** Thought Current — temporal pattern in intent history */
export interface ThoughtCurrent {
  pattern_type: string;
  description: string;
  confidence: number;
  related_intents: string[];
}

/** Predicted Edge — edge prophecy suggestion */
export interface PredictedEdge {
  source_id: string;
  target_id: string;
  source_label: string;
  target_label: string;
  probability: number;
  reason: string;
  evidence_type: string;
}

/** Refraction Insights — aggregated band usage statistics */
export interface RefractionInsights {
  total_refractions: number;
  band_distribution: Record<string, number>;
  band_by_query_type: Record<string, Record<string, number>>;
  blind_spots: string[];
  growth_score: number;
  insights: string[];
}

/** Domain Profile — learned user domain expertise */
export interface DomainProfile {
  domain_counts: Record<string, number>;
  total_queries: number;
  primary_domain: string;
  confidence: number;
  last_updated: string;
}

/** Model Recommendation — based on historical performance */
export interface ModelRecommendation {
  domain: string;
  recommended_model: string;
  avg_latency_ms: number;
  satisfaction_rate: number;
  sample_count: number;
  comparison: string | null;
}

/** System hardware info for model recommendations */
export interface SystemInfo {
  total_ram_gb: number;
  available_ram_gb: number;
  cpu_count: number;
  os: string;
  arch: string;
}

// ─── Brain Wrapped + Cognitive Fingerprint ──────────────

/** Deterministic visual signature of a cognitive profile. */
export interface CognitiveFingerprint {
  hash: string;
  palette: string[];
  shape_points: [number, number][];
  rotation: number;
  archetype: string;
  archetype_tagline: string;
  seed: number;
}

export interface AxisLabels {
  depth: string;
  creativity: string;
  formality: string;
  technical_level: string;
  example_preference: string;
}

export interface CurrentSummary {
  theme: string;
  frequency: number;
  momentum: "rising" | "steady" | "fading";
}

export interface RefractionSummary {
  dominant_band: string;
  dominant_pct: number;
  blind_spot: string | null;
  growth_score: number;
}

export interface LifetimeStats {
  total_intents: number;
  total_nodes: number;
  total_edges: number;
  days_active: number;
  interactions: number;
  favorite_archetype_phrase: string;
}

/** Complete Brain Wrapped snapshot — feeds the animated story UI. */
export interface BrainSnapshot {
  fingerprint: CognitiveFingerprint;
  profile: CognitiveProfile;
  axis_labels: AxisLabels;
  drift: CognitiveDrift | null;
  evolution_summary: string;
  top_currents: CurrentSummary[];
  prophecy_count: number;
  top_prophecies: PredictedEdge[];
  refraction: RefractionSummary | null;
  stats: LifetimeStats;
  generated_at: string;
  schema_version: number;
}

/** Cognitive compatibility score between two profiles. */
export interface CompatibilityScore {
  score: number;
  axis_distances: CognitiveDeltaSet;
  interpretation: string;
  shared_archetype: boolean;
}
