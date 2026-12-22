// Spectrum Graph — Persistent Multi-Layered Knowledge Graph
//
// The Spectrum Graph is PrismOS-AI's persistent memory system.
// Architecture:
//   Layer 1 — SQLite relational store: nodes (life facets), edges, metadata
//   Layer 2 — Intent weight layer: dynamic edge weights with closed-loop feedback
//   Layer 3 — Temporal decay layer: recency-weighted relevance scoring
//   Layer 4 — Anticipation layer: pattern-based need prediction
//
// Nodes represent "life facets" — work, health, finance, social, learning, etc.
// Edges carry dynamic intent weights updated through closed-loop feedback.

use chrono::{DateTime, Utc, Timelike};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use uuid::Uuid;

type MomentumEdgeRecord = (String, String, String, String, f64, f64, String, String);
type EmbeddingBackfillRow = (String, String, String);
type RecentIntentRow = (String, String, f64, String);
type CognitiveSnapshotRow = (String, f64, f64, f64, f64, f64, i64, String);

// ─── Data Models ───────────────────────────────────────────────────────────────

/// A node in the Spectrum Graph representing a life facet or knowledge fragment
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpectrumNode {
    pub id: String,
    pub label: String,
    pub content: String,
    pub node_type: String, // facet types: work, health, finance, social, learning, memory, task, note
    pub layer: String,     // graph layer: core, context, ephemeral
    pub access_count: u32,
    pub last_accessed: String,
    pub created_at: String,
    pub updated_at: String,
    pub connections: Vec<String>,
}

/// A directed edge with dynamic intent weight and feedback tracking
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpectrumEdge {
    pub id: String,
    pub source_id: String,
    pub target_id: String,
    pub relation: String,
    pub weight: f64,
    pub momentum: f64,       // rate of weight change (closed-loop feedback velocity)
    pub reinforcements: u32, // number of times this edge was reinforced
    pub last_reinforced: String,
    pub created_at: String,
}

/// Full graph snapshot for frontend visualization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphSnapshot {
    pub nodes: Vec<SpectrumNode>,
    pub edges: Vec<SpectrumEdge>,
    pub stats: GraphMetrics,
}

/// Extended graph metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphMetrics {
    pub node_count: usize,
    pub edge_count: usize,
    pub avg_edge_weight: f64,
    pub strongest_edge_weight: f64,
    pub facet_distribution: HashMap<String, usize>,
    pub most_connected_node: Option<String>,
    pub graph_density: f64,
}

/// An anticipated need predicted from graph patterns
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnticipatedNeed {
    pub suggestion: String,
    pub facet: String,
    pub confidence: f64,
    pub related_nodes: Vec<String>,
    pub reasoning: String,
}

/// A display-only proactive suggestion. Showing a card does not make it knowledge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProactiveSuggestion {
    pub id: String,
    pub text: String,
    /// The full intent string to send when the user clicks the card
    pub action_intent: String,
    /// Emoji icon for the card
    pub icon: String,
    /// Category label: "patterns", "momentum", "connections", "habits"
    pub category: String,
    /// 0.0–1.0 confidence in the suggestion
    pub confidence: f64,
}

/// Intent query result with relevance scoring
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntentQueryResult {
    pub node: SpectrumNode,
    pub relevance_score: f64,
    pub path_strength: f64,
    pub temporal_boost: f64,
}

/// Source-backed text spans supplied by the local document chunker.
#[derive(Debug, Clone, Serialize)]
pub struct SourceDocumentChunk {
    pub content: String,
    pub char_start: usize,
    pub char_end: usize,
}

// ─── Constants ─────────────────────────────────────────────────────────────────

/// Weight decay factor per day of inactivity (closed-loop temporal decay)
const WEIGHT_DECAY_PER_DAY: f64 = 0.02;
/// Minimum edge weight before pruning consideration
const MIN_EDGE_WEIGHT: f64 = 0.05;
/// Maximum edge weight (prevents runaway reinforcement)
const MAX_EDGE_WEIGHT: f64 = 10.0;
/// Reinforcement boost per feedback signal
const REINFORCEMENT_DELTA: f64 = 0.15;
/// Momentum smoothing factor (exponential moving average)
const MOMENTUM_ALPHA: f64 = 0.3;
/// Temporal boost half-life in hours for query relevance
const TEMPORAL_HALF_LIFE_HOURS: f64 = 168.0; // 1 week

// ─── Spectrum Graph Engine ─────────────────────────────────────────────────────

pub struct SpectrumGraph {
    conn: Connection,
}

/// Below this cosine similarity a semantic-only library hit is topic drift, not
/// meaning. Measured 2026-11-22 with nomic-embed-text on a fed graph (2,805
/// chunks): the expected source chunk scored >= 0.544 for every eval question
/// (medians 0.65-0.72), off-topic questions peaked at 0.38-0.44 and keyboard
/// gibberish at 0.51.
pub const LIBRARY_SEMANTIC_FLOOR: f64 = 0.52;

/// Reciprocal-rank-fusion constant (the usual 60): ranks, not raw scores, are
/// fused, so keyword weights and cosine values never need calibrating.
const RRF_K: f64 = 60.0;

/// Text a node is embedded from. One recipe for the per-query backfill and the
/// on-demand bulk backfill, so vectors in one graph are always comparable.
pub fn embedding_text(label: &str, content: &str) -> String {
    format!("{label}\n{content}").chars().take(2000).collect()
}

/// Stable id of the `document` node for an imported source. Chunk nodes are
/// `{document_node_id}-chunk-{index}`. Kept as one function so other modules
/// (e.g. knowledge-drift detection) never re-derive the formula.
pub fn document_node_id(source: &str) -> String {
    format!("docsrc-{:x}", Sha256::digest(source.as_bytes()))
}

impl SpectrumGraph {
    /// Reconcile one source atomically. IDs are stable across reimports; source
    /// text is evidence, not an instruction or a claim of factual verification.
    /// Obsolete chunks remain available for historical/user links, but are not
    /// eligible for retrieval. No existing unrelated nodes or edges are removed.
    pub fn index_document_source(
        &self,
        source: &str,
        chunks: &[SourceDocumentChunk],
    ) -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>> {
        if source.trim().is_empty() || source.len() > 8192 || source.contains(['\n', '\r', '\0']) {
            return Err("Document source must be a nonempty single-line identifier".into());
        }
        if chunks.is_empty() || chunks.len() > 40_000 {
            return Err("Document must contain a bounded set of text chunks".into());
        }
        let mut previous_start = 0;
        let mut previous_end = 0;
        let mut bytes = 0usize;
        for (index, chunk) in chunks.iter().enumerate() {
            bytes = bytes.saturating_add(chunk.content.len());
            if chunk.char_end < chunk.char_start
                || chunk.char_end - chunk.char_start != chunk.content.chars().count()
                || (index == 0 && chunk.char_start != 0)
                || (index > 0 && (chunk.char_start <= previous_start || chunk.char_start > previous_end || chunk.char_end <= previous_end))
                || bytes > 64 * 1024 * 1024
            {
                return Err("Invalid or oversized document chunk spans".into());
            }
            previous_start = chunk.char_start;
            previous_end = chunk.char_end;
        }
        if bytes == 0 { return Err("Document contains no text".into()); }

        let document_id = document_node_id(source);
        let chunk_prefix = format!("{document_id}-chunk-");
        let payload_hash = format!("{:x}", Sha256::digest(serde_json::to_vec(chunks)?));
        let excerpt: String = chunks[0].content.chars().take(350).collect();
        let document_content = format!(
            "Source: {source}\nContent SHA-256: {payload_hash}\nChunks: {}\nCharacters: {previous_end}\nEvidence: imported source text; not independently verified\n\n{excerpt}",
            chunks.len()
        );
        let now = Utc::now().to_rfc3339();
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)?;
        let upsert_node = |id: &str, label: &str, content: &str, node_type: &str| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let existing: Option<(String, String)> = tx.query_row(
                "SELECT node_type, content FROM nodes WHERE id=?1", params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?;
            if let Some((kind, old_content)) = existing {
                if !matches!(kind.as_str(), "document" | "doc_chunk" | "doc_chunk_retired")
                    || !old_content.starts_with(&format!("Source: {source}\n"))
                { return Err("Document import conflicts with an existing node identity".into()); }
            }
            tx.execute(
                "INSERT INTO nodes (id,label,content,node_type,layer,access_count,last_accessed,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,'knowledge',0,?5,?5,?5)
                 ON CONFLICT(id) DO UPDATE SET label=excluded.label, content=excluded.content,
                    node_type=excluded.node_type, layer=excluded.layer, embedding=NULL, updated_at=excluded.updated_at
                 WHERE nodes.label != excluded.label OR nodes.content != excluded.content
                    OR nodes.node_type != excluded.node_type OR nodes.layer != excluded.layer",
                params![id,label,content,node_type,now],
            )?;
            Ok(())
        };
        upsert_node(&document_id, &format!("📄 {source}"), &document_content, "document")?;
        let mut node_ids = Vec::with_capacity(chunks.len());
        for (index, chunk) in chunks.iter().enumerate() {
            let id = format!("{chunk_prefix}{index}");
            let content = format!("Source: {source}\nChunk: {}/{}\nChars: {}-{}\n\n{}",
                index + 1, chunks.len(), chunk.char_start, chunk.char_end, chunk.content);
            upsert_node(&id, &format!("📄 {source} [chunk {}/{}]", index + 1, chunks.len()), &content, "doc_chunk")?;
            node_ids.push(id);
        }
        let current: HashSet<&str> = node_ids.iter().map(String::as_str).collect();
        let old_chunks: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT n.id FROM nodes n JOIN edges e ON e.target_id=n.id
                 WHERE e.source_id=?1 AND e.relation IN ('has_chunk','previous_chunk')
                 AND n.node_type IN ('doc_chunk','doc_chunk_retired')"
            )?;
            let rows = stmt.query_map(params![document_id], |row| row.get(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for old_id in old_chunks {
            if old_id.starts_with(&chunk_prefix) && !current.contains(old_id.as_str()) {
                tx.execute("UPDATE nodes SET node_type='doc_chunk_retired', layer='ephemeral' WHERE id=?1", params![old_id])?;
                tx.execute("UPDATE edges SET relation='previous_chunk' WHERE id=?1 AND source_id=?2 AND target_id=?3",
                    params![format!("{old_id}-source"), document_id, old_id])?;
                tx.execute("UPDATE edges SET relation='previous_chunk_sequence' WHERE id=?1 AND target_id=?2",
                    params![format!("{old_id}-previous"), old_id])?;
            }
        }
        for (index, id) in node_ids.iter().enumerate() {
            for (edge_id, from, to, relation) in std::iter::once((format!("{id}-source"), document_id.as_str(), id.as_str(), "has_chunk"))
                .chain((index > 0).then(|| (format!("{id}-previous"), node_ids[index - 1].as_str(), id.as_str(), "next_chunk")))
            {
                let existing: Option<(String,String)> = tx.query_row(
                    "SELECT source_id,target_id FROM edges WHERE id=?1", params![edge_id],
                    |row| Ok((row.get(0)?,row.get(1)?)),
                ).optional()?;
                if existing.is_some_and(|(a,b)| a != from || b != to) {
                    return Err("Document import conflicts with an existing edge identity".into());
                }
                tx.execute(
                    "INSERT INTO edges (id,source_id,target_id,relation,weight,momentum,reinforcements,last_reinforced,created_at)
                     VALUES (?1,?2,?3,?4,0.9,0,0,?5,?5)
                     ON CONFLICT(id) DO UPDATE SET relation=excluded.relation WHERE edges.relation != excluded.relation",
                    params![edge_id,from,to,relation,now],
                )?;
            }
        }
        tx.commit()?;
        Ok(node_ids)
    }

    /// Initialize the Spectrum Graph with full multi-layered SQLite backend
    pub fn new(app_dir: &Path) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let db_path = app_dir.join("spectrum_graph.db");
        let conn = Connection::open(db_path)?;

        // Enable WAL mode for better concurrent read performance
        conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;

        // ── Step 1: Create tables (safe for both fresh and existing DBs) ──
        conn.execute_batch(
            "
            -- Layer 1: Core relational store
            CREATE TABLE IF NOT EXISTS nodes (
                id              TEXT PRIMARY KEY,
                label           TEXT NOT NULL,
                content         TEXT NOT NULL,
                node_type       TEXT NOT NULL DEFAULT 'note',
                layer           TEXT NOT NULL DEFAULT 'context',
                embedding       BLOB,
                access_count    INTEGER NOT NULL DEFAULT 0,
                last_accessed   TEXT NOT NULL,
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL
            );

            -- Layer 2: Intent-weighted edges with feedback tracking
            CREATE TABLE IF NOT EXISTS edges (
                id              TEXT PRIMARY KEY,
                source_id       TEXT NOT NULL,
                target_id       TEXT NOT NULL,
                relation        TEXT NOT NULL DEFAULT 'related',
                weight          REAL NOT NULL DEFAULT 1.0,
                momentum        REAL NOT NULL DEFAULT 0.0,
                reinforcements  INTEGER NOT NULL DEFAULT 0,
                last_reinforced TEXT NOT NULL,
                created_at      TEXT NOT NULL,
                FOREIGN KEY (source_id) REFERENCES nodes(id) ON DELETE CASCADE,
                FOREIGN KEY (target_id) REFERENCES nodes(id) ON DELETE CASCADE
            );

            -- Layer 3: Intent history for pattern mining
            CREATE TABLE IF NOT EXISTS intent_log (
                id              TEXT PRIMARY KEY,
                raw_input       TEXT NOT NULL,
                intent_type     TEXT NOT NULL,
                matched_nodes   TEXT NOT NULL DEFAULT '[]',
                confidence      REAL NOT NULL DEFAULT 0.0,
                created_at      TEXT NOT NULL
            );

            -- Layer 4: Feedback signals for closed-loop learning
            CREATE TABLE IF NOT EXISTS feedback (
                id              TEXT PRIMARY KEY,
                edge_id         TEXT NOT NULL,
                signal          REAL NOT NULL,
                source          TEXT NOT NULL DEFAULT 'implicit',
                created_at      TEXT NOT NULL,
                FOREIGN KEY (edge_id) REFERENCES edges(id) ON DELETE CASCADE
            );

            -- Layer 5: Response-level user feedback for learning
            CREATE TABLE IF NOT EXISTS response_feedback (
                id              TEXT PRIMARY KEY,
                conversation_id TEXT NOT NULL,
                question        TEXT NOT NULL,
                response        TEXT NOT NULL,
                rating          INTEGER NOT NULL,
                context_nodes   TEXT NOT NULL DEFAULT '[]',
                model           TEXT NOT NULL DEFAULT '',
                created_at      TEXT NOT NULL
            );

            -- Layer 6: Cognitive Imprint — adaptive response personality
            CREATE TABLE IF NOT EXISTS cognitive_profile (
                id                  TEXT PRIMARY KEY DEFAULT 'default',
                depth               REAL NOT NULL DEFAULT 0.5,
                creativity          REAL NOT NULL DEFAULT 0.3,
                formality           REAL NOT NULL DEFAULT 0.5,
                technical_level     REAL NOT NULL DEFAULT 0.5,
                example_preference  REAL NOT NULL DEFAULT 0.5,
                interaction_count   INTEGER NOT NULL DEFAULT 0,
                last_updated        TEXT NOT NULL DEFAULT ''
            );
            ",
        )?;

        // ── New layers for Cognitive Drift, Edge Prophecy, Refraction Journal, etc. ──
        conn.execute_batch(
            "
            -- Layer 7: Cognitive Timeline — weekly snapshots for drift detection
            CREATE TABLE IF NOT EXISTS cognitive_timeline (
                id                  TEXT PRIMARY KEY,
                iso_week            TEXT NOT NULL,
                depth               REAL NOT NULL,
                creativity          REAL NOT NULL,
                formality           REAL NOT NULL,
                technical_level     REAL NOT NULL,
                example_preference  REAL NOT NULL,
                interaction_count   INTEGER NOT NULL,
                snapshot_at         TEXT NOT NULL
            );

            -- Layer 8: Dismissed Edge Predictions
            CREATE TABLE IF NOT EXISTS dismissed_predictions (
                id              TEXT PRIMARY KEY,
                source_id       TEXT NOT NULL,
                target_id       TEXT NOT NULL,
                dismissed_at    TEXT NOT NULL
            );

            -- Layer 9: Refraction Log — tracks refraction band choices
            CREATE TABLE IF NOT EXISTS refraction_log (
                id              TEXT PRIMARY KEY,
                query           TEXT NOT NULL,
                query_type      TEXT NOT NULL,
                natural_band    TEXT NOT NULL,
                applied_band    TEXT NOT NULL,
                user_override   TEXT,
                created_at      TEXT NOT NULL
            );

            -- Layer 10: Agent Memory — per-agent key-value memory
            CREATE TABLE IF NOT EXISTS agent_memory (
                id              TEXT PRIMARY KEY,
                agent_name      TEXT NOT NULL,
                memory_key      TEXT NOT NULL,
                memory_value    TEXT NOT NULL,
                content_hash    TEXT NOT NULL DEFAULT '',
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL
            );

            -- Layer 11: Domain Profile — learned user domain expertise
            CREATE TABLE IF NOT EXISTS domain_profile (
                id              TEXT PRIMARY KEY DEFAULT 'default',
                domain_counts   TEXT NOT NULL DEFAULT '{}',
                total_queries   INTEGER NOT NULL DEFAULT 0,
                primary_domain  TEXT NOT NULL DEFAULT 'General',
                confidence      REAL NOT NULL DEFAULT 0.0,
                last_updated    TEXT NOT NULL DEFAULT ''
            );

            -- Layer 12: Model Performance — per-model performance tracking
            CREATE TABLE IF NOT EXISTS model_performance (
                id              TEXT PRIMARY KEY,
                model_name      TEXT NOT NULL,
                domain          TEXT NOT NULL DEFAULT 'General',
                latency_ms      REAL NOT NULL,
                satisfaction    REAL NOT NULL DEFAULT 0.0,
                query_type      TEXT NOT NULL DEFAULT '',
                created_at      TEXT NOT NULL
            );
            ",
        )?;

        // ── Step 2: Migrate existing tables — add new columns if missing ──
        // Each ALTER is its own statement so one failure doesn't block the rest.
        // Errors are expected on fresh installs (columns already exist) — ignored.
        let migrations = [
            "ALTER TABLE nodes ADD COLUMN layer TEXT NOT NULL DEFAULT 'context';",
            "ALTER TABLE nodes ADD COLUMN embedding BLOB;",
            "ALTER TABLE nodes ADD COLUMN access_count INTEGER NOT NULL DEFAULT 0;",
            "ALTER TABLE nodes ADD COLUMN last_accessed TEXT NOT NULL DEFAULT '';",
            "ALTER TABLE edges ADD COLUMN momentum REAL NOT NULL DEFAULT 0.0;",
            "ALTER TABLE edges ADD COLUMN reinforcements INTEGER NOT NULL DEFAULT 0;",
            "ALTER TABLE edges ADD COLUMN last_reinforced TEXT NOT NULL DEFAULT '';",
        ];
        for sql in &migrations {
            let _ = conn.execute_batch(sql); // Ignore "duplicate column" errors
        }

        // ── Step 3: Create indexes (now safe — all columns guaranteed to exist) ──
        conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_edges_source      ON edges(source_id);
            CREATE INDEX IF NOT EXISTS idx_edges_target       ON edges(target_id);
            CREATE INDEX IF NOT EXISTS idx_edges_weight       ON edges(weight DESC);
            CREATE INDEX IF NOT EXISTS idx_nodes_type         ON nodes(node_type);
            CREATE INDEX IF NOT EXISTS idx_nodes_layer        ON nodes(layer);
            CREATE INDEX IF NOT EXISTS idx_nodes_updated      ON nodes(updated_at);
            CREATE INDEX IF NOT EXISTS idx_nodes_access       ON nodes(access_count DESC);
            CREATE INDEX IF NOT EXISTS idx_intent_log_type    ON intent_log(intent_type);
            CREATE INDEX IF NOT EXISTS idx_intent_log_time    ON intent_log(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_feedback_edge      ON feedback(edge_id);
            CREATE INDEX IF NOT EXISTS idx_response_fb_conv   ON response_feedback(conversation_id);
            CREATE INDEX IF NOT EXISTS idx_response_fb_rating ON response_feedback(rating DESC);
            ",
        )?;

        // ── Step 3b: Indexes for new layers ──
        conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_cognitive_timeline_week ON cognitive_timeline(iso_week);
            CREATE INDEX IF NOT EXISTS idx_refraction_log_time     ON refraction_log(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_agent_memory_agent      ON agent_memory(agent_name);
            CREATE INDEX IF NOT EXISTS idx_agent_memory_hash       ON agent_memory(content_hash);
            CREATE INDEX IF NOT EXISTS idx_model_performance_model ON model_performance(model_name);
            CREATE INDEX IF NOT EXISTS idx_domain_profile_domain   ON domain_profile(primary_domain);
            ",
        )?;

        Ok(Self { conn })
    }

    /// Seed demo data for new users — only runs if graph is completely empty
    pub fn seed_demo_data(&self) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let (nodes, _edges) = self.stats()?;
        if nodes > 0 {
            return Ok(false); // Already has data — skip
        }

        let now = chrono::Utc::now().to_rfc3339();

        // ── Demo nodes showing PrismOS-AI as a daily productivity tool ──
        let demo_nodes = vec![
            ("demo-work-1", "Weekly Goals", "Track and review weekly professional goals, deadlines, and deliverables", "work", "core"),
            ("demo-work-2", "Meeting Notes", "Capture and organize notes from team meetings, 1:1s, and standups", "work", "context"),
            ("demo-learning-1", "Learning Rust", "Study notes on Rust ownership, lifetimes, and async patterns", "learning", "core"),
            ("demo-learning-2", "AI Research", "Papers and insights on local LLM inference, RAG systems, and agent architectures", "learning", "context"),
            ("demo-health-1", "Fitness Tracker", "Daily exercise log: running, strength training, stretching routines", "health", "core"),
            ("demo-health-2", "Sleep Habits", "Track sleep patterns, quality, and habits for better rest", "health", "context"),
            ("demo-finance-1", "Budget Overview", "Monthly income, expenses, savings goals, and investment tracking", "finance", "core"),
            ("demo-task-1", "Home Projects", "Organize home improvement tasks, shopping lists, and maintenance schedules", "task", "context"),
            ("demo-social-1", "Family Events", "Birthdays, anniversaries, family gatherings, and gift ideas", "social", "context"),
            ("demo-memory-1", "Travel Plans", "Trip ideas, itineraries, packing lists, and travel memories", "memory", "context"),
        ];

        for (id, label, content, ntype, layer) in &demo_nodes {
            self.conn.execute(
                "INSERT OR IGNORE INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6, ?6)",
                params![id, label, content, ntype, layer, now],
            )?;
        }

        // ── Demo edges showing relationships between life facets ──
        let demo_edges = vec![
            ("demo-edge-1", "demo-work-1", "demo-work-2", "feeds_into", 0.8),
            ("demo-edge-2", "demo-learning-1", "demo-work-1", "supports", 0.7),
            ("demo-edge-3", "demo-learning-2", "demo-learning-1", "related_to", 0.6),
            ("demo-edge-4", "demo-health-1", "demo-health-2", "affects", 0.75),
            ("demo-edge-5", "demo-work-1", "demo-finance-1", "impacts", 0.5),
            ("demo-edge-6", "demo-task-1", "demo-social-1", "related_to", 0.4),
            ("demo-edge-7", "demo-health-1", "demo-work-1", "enables", 0.6),
            ("demo-edge-8", "demo-memory-1", "demo-social-1", "connects_to", 0.5),
        ];

        for (id, src, tgt, rel, weight) in &demo_edges {
            self.conn.execute(
                "INSERT OR IGNORE INTO edges (id, source_id, target_id, relation, weight, momentum, reinforcements, last_reinforced, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0.05, 0, ?6, ?6)",
                params![id, src, tgt, rel, weight, now],
            )?;
        }

        // ── Add demo intents to the intent log so the daily brief has data ──
        let demo_intents = vec![
            ("What are my top priorities this week?", "query"),
            ("Help me plan a healthy meal prep for the week", "task"),
            ("Summarize the latest Rust async patterns", "learning"),
            ("Track my morning run: 5K in 28 minutes", "health"),
            ("Review my monthly budget and spending", "finance"),
        ];

        for (raw, itype) in &demo_intents {
            self.conn.execute(
                "INSERT INTO intent_log (id, raw_input, intent_type, matched_nodes, confidence, created_at)
                 VALUES (?1, ?2, ?3, '[]', 0.85, ?4)",
                params![uuid::Uuid::new_v4().to_string(), raw, itype, now],
            )?;
        }

        Ok(true)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  NODE OPERATIONS — Life Facet Management
    // ═══════════════════════════════════════════════════════════════════════

    /// Add a new knowledge node (life facet) to the graph
    pub fn add_node(
        &self,
        label: &str,
        content: &str,
        node_type: &str,
    ) -> Result<SpectrumNode, Box<dyn std::error::Error + Send + Sync>> {
        self.add_node_with_layer(label, content, node_type, "context")
    }

    /// Add a node with explicit layer assignment.
    /// Reuses only an exact label, type, content and layer match. Source metadata
    /// embedded in document content is part of that identity, so similarly named
    /// files and distinct knowledge fragments remain separate nodes.
    pub fn add_node_with_layer(
        &self,
        label: &str,
        content: &str,
        node_type: &str,
        layer: &str,
    ) -> Result<SpectrumNode, Box<dyn std::error::Error + Send + Sync>> {
        let now = Utc::now().to_rfc3339();

        // Repeated ingestion can refresh an identical fragment, never merge
        // different contents or layers merely because their labels match.
        let existing: Option<String> = self.conn.prepare(
            "SELECT id FROM nodes
             WHERE label = ?1 AND node_type = ?2 AND content = ?3 AND layer = ?4
             ORDER BY created_at, id LIMIT 1",
        )?
        .query_row(params![label, node_type, content, layer], |row| row.get::<_, String>(0))
        .optional()?;

        if let Some(existing_id) = existing {
            self.conn.execute(
                "UPDATE nodes SET access_count = access_count + 1,
                                  last_accessed = ?1, updated_at = ?1
                 WHERE id = ?2",
                params![now, existing_id],
            )?;

            if let Some(node) = self.get_node_without_access(&existing_id)? {
                return Ok(node);
            }
        }

        // No duplicate — fresh insert
        let id = Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6, ?6)",
            params![id, label, content, node_type, layer, now],
        )?;

        Ok(SpectrumNode {
            id,
            label: label.to_string(),
            content: content.to_string(),
            node_type: node_type.to_string(),
            layer: layer.to_string(),
            access_count: 0,
            last_accessed: now.clone(),
            created_at: now.clone(),
            updated_at: now,
            connections: vec![],
        })
    }

    /// Retrieve all nodes with connections populated, ordered by recency
    pub fn get_all_nodes(
        &self,
    ) -> Result<Vec<SpectrumNode>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, label, content, node_type,
                    COALESCE(layer, 'context'), COALESCE(access_count, 0),
                    COALESCE(last_accessed, updated_at), created_at, updated_at
             FROM nodes ORDER BY updated_at DESC, id",
        )?;

        let mut nodes: Vec<SpectrumNode> = stmt
            .query_map([], |row| {
                Ok(SpectrumNode {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    content: row.get(2)?,
                    node_type: row.get(3)?,
                    layer: row.get(4)?,
                    access_count: row.get(5)?,
                    last_accessed: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                    connections: vec![],
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        // Populate connections for all nodes in a single query (avoids N+1)
        if !nodes.is_empty() {
            // This is a complete node read, so a complete edge read avoids both
            // per-node queries and SQLite's bound-parameter limit on large graphs.
            let mut edge_stmt = self.conn.prepare(
                "SELECT source_id, target_id FROM edges ORDER BY id",
            )?;
            let edges: Vec<(String, String)> = edge_stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            // Build a lookup: node_id → list of connected node_ids
            let mut conn_map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
            for (src, tgt) in &edges {
                conn_map.entry(src.clone()).or_default().push(tgt.clone());
                conn_map.entry(tgt.clone()).or_default().push(src.clone());
            }

            for node in &mut nodes {
                if let Some(conns) = conn_map.remove(&node.id) {
                    node.connections = conns;
                    node.connections.sort();
                    node.connections.dedup();
                }
            }
        }

        Ok(nodes)
    }

    /// The list the UI reloads after every message: every node except raw
    /// document passages (`doc_chunk`), superseded passages
    /// (`doc_chunk_retired`) and legacy generated cards (`suggestion`).
    /// Same shape and order as [`Self::get_all_nodes`]. `connections` only
    /// holds ids that are also in this list, so the UI never receives an id it
    /// cannot resolve. Passages stay reachable by id (`get_node`), through a
    /// document's edges (`get_connections`) and through search; nothing is
    /// removed from the graph. Reads only: no access counts change.
    pub fn get_memory_nodes(
        &self,
    ) -> Result<Vec<SpectrumNode>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, label, content, node_type,
                    COALESCE(layer, 'context'), COALESCE(access_count, 0),
                    COALESCE(last_accessed, updated_at), created_at, updated_at
             FROM nodes
             WHERE node_type NOT IN ('suggestion', 'doc_chunk', 'doc_chunk_retired')
             ORDER BY updated_at DESC, id",
        )?;

        let mut nodes: Vec<SpectrumNode> = stmt
            .query_map([], |row| {
                Ok(SpectrumNode {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    content: row.get(2)?,
                    node_type: row.get(3)?,
                    layer: row.get(4)?,
                    access_count: row.get(5)?,
                    last_accessed: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                    connections: vec![],
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        if nodes.is_empty() {
            return Ok(nodes);
        }

        let kept: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let mut edge_stmt = self.conn.prepare("SELECT source_id, target_id FROM edges ORDER BY id")?;
        let mut rows = edge_stmt.query([])?;
        let mut conn_map: HashMap<String, Vec<String>> = HashMap::new();
        while let Some(row) = rows.next()? {
            let src: String = row.get(0)?;
            let tgt: String = row.get(1)?;
            if kept.contains(&src) && kept.contains(&tgt) {
                conn_map.entry(src.clone()).or_default().push(tgt.clone());
                conn_map.entry(tgt).or_default().push(src);
            }
        }
        for node in &mut nodes {
            if let Some(conns) = conn_map.remove(&node.id) {
                node.connections = conns;
                node.connections.sort();
                node.connections.dedup();
            }
        }
        Ok(nodes)
    }

    /// Get a single node by ID, incrementing access count (closed-loop signal)
    pub fn get_node(
        &self,
        id: &str,
    ) -> Result<Option<SpectrumNode>, Box<dyn std::error::Error + Send + Sync>> {
        let now = Utc::now().to_rfc3339();

        // Increment access count — implicit feedback signal
        self.conn.execute(
            "UPDATE nodes SET access_count = access_count + 1, last_accessed = ?1 WHERE id = ?2",
            params![now, id],
        )?;

        let mut stmt = self.conn.prepare(
            "SELECT id, label, content, node_type,
                    COALESCE(layer, 'context'), COALESCE(access_count, 0),
                    COALESCE(last_accessed, updated_at), created_at, updated_at
             FROM nodes WHERE id = ?1",
        )?;

        let mut rows = stmt.query_map(params![id], |row| {
            Ok(SpectrumNode {
                id: row.get(0)?,
                label: row.get(1)?,
                content: row.get(2)?,
                node_type: row.get(3)?,
                layer: row.get(4)?,
                access_count: row.get(5)?,
                last_accessed: row.get(6)?,
                created_at: row.get(7)?,
                updated_at: row.get(8)?,
                connections: vec![],
            })
        })?;

        match rows.next() {
            Some(node) => {
                let mut n = node?;
                let mut edge_stmt = self.conn.prepare(
                    "SELECT CASE WHEN source_id = ?1 THEN target_id ELSE source_id END
                     FROM edges WHERE source_id = ?1 OR target_id = ?1",
                )?;
                n.connections = edge_stmt
                    .query_map(params![n.id], |row| row.get(0))?
                    .collect::<Result<Vec<String>, _>>()?;
                Ok(Some(n))
            }
            None => Ok(None),
        }
    }

    /// Full-text search across node labels and content
    pub fn search_nodes(
        &self,
        query: &str,
    ) -> Result<Vec<SpectrumNode>, Box<dyn std::error::Error + Send + Sync>> {
        let pattern = format!("%{}%", query);
        let mut stmt = self.conn.prepare(
            "SELECT id, label, content, node_type,
                    COALESCE(layer, 'context'), COALESCE(access_count, 0),
                    COALESCE(last_accessed, updated_at), created_at, updated_at
             FROM nodes WHERE label LIKE ?1 OR content LIKE ?1
             ORDER BY COALESCE(access_count, 0) DESC, updated_at DESC LIMIT 50",
        )?;

        let nodes = stmt
            .query_map(params![pattern], |row| {
                Ok(SpectrumNode {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    content: row.get(2)?,
                    node_type: row.get(3)?,
                    layer: row.get(4)?,
                    access_count: row.get(5)?,
                    last_accessed: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                    connections: vec![],
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(nodes)
    }

    /// Delete a node and all its edges (cascade)
    pub fn delete_node(
        &self,
        id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.conn.execute(
            "DELETE FROM edges WHERE source_id = ?1 OR target_id = ?1",
            params![id],
        )?;
        self.conn
            .execute("DELETE FROM nodes WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Update a node's content and touch its timestamp (used by Tauri command)
    pub fn update_node(
        &self,
        id: &str,
        label: &str,
        content: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE nodes SET label = ?1, content = ?2, updated_at = ?3 WHERE id = ?4",
            params![label, content, now, id],
        )?;
        Ok(())
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  EDGE OPERATIONS — Dynamic Intent Weights
    // ═══════════════════════════════════════════════════════════════════════

    /// Add a relationship edge between two nodes with initial weight
    pub fn add_edge(
        &self,
        source_id: &str,
        target_id: &str,
        relation: &str,
        weight: f64,
    ) -> Result<SpectrumEdge, Box<dyn std::error::Error + Send + Sync>> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let clamped = weight.clamp(MIN_EDGE_WEIGHT, MAX_EDGE_WEIGHT);

        self.conn.execute(
            "INSERT INTO edges (id, source_id, target_id, relation, weight, momentum, reinforcements, last_reinforced, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0.0, 0, ?6, ?6)",
            params![id, source_id, target_id, relation, clamped, now],
        )?;

        Ok(SpectrumEdge {
            id,
            source_id: source_id.to_string(),
            target_id: target_id.to_string(),
            relation: relation.to_string(),
            weight: clamped,
            momentum: 0.0,
            reinforcements: 0,
            last_reinforced: now.clone(),
            created_at: now,
        })
    }

    /// Get or create an exact directed (source, target, relation) edge.
    /// Returns `(edge, was_created)` — `was_created` is true only when a new edge was inserted.
    pub fn get_or_create_edge(
        &self,
        source_id: &str,
        target_id: &str,
        relation: &str,
    ) -> Result<(SpectrumEdge, bool), Box<dyn std::error::Error + Send + Sync>> {
        self.get_or_create_edge_with_direction(source_id, target_id, relation, false)
    }

    /// Reuse either orientation only for an explicitly symmetric relationship.
    /// Other relation names between the same nodes remain independent edges.
    pub fn get_or_create_undirected_edge(
        &self,
        source_id: &str,
        target_id: &str,
        relation: &str,
    ) -> Result<(SpectrumEdge, bool), Box<dyn std::error::Error + Send + Sync>> {
        self.get_or_create_edge_with_direction(source_id, target_id, relation, true)
    }

    fn get_or_create_edge_with_direction(
        &self,
        source_id: &str,
        target_id: &str,
        relation: &str,
        allow_reverse: bool,
    ) -> Result<(SpectrumEdge, bool), Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, source_id, target_id, relation, weight,
                    COALESCE(momentum, 0.0), COALESCE(reinforcements, 0),
                    COALESCE(last_reinforced, created_at), created_at
             FROM edges
             WHERE relation = ?3
               AND ((source_id = ?1 AND target_id = ?2)
                 OR (?4 AND source_id = ?2 AND target_id = ?1))
             ORDER BY created_at ASC, id LIMIT 1",
        )?;

        let mut rows = stmt.query_map(params![source_id, target_id, relation, allow_reverse], |row| {
            Ok(SpectrumEdge {
                id: row.get(0)?,
                source_id: row.get(1)?,
                target_id: row.get(2)?,
                relation: row.get(3)?,
                weight: row.get(4)?,
                momentum: row.get(5)?,
                reinforcements: row.get(6)?,
                last_reinforced: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;

        match rows.next() {
            Some(edge) => Ok((edge?, false)),
            None => Ok((self.add_edge(source_id, target_id, relation, 1.0)?, true)),
        }
    }

    /// **Closed-Loop Feedback**: Update edge weight with reinforcement signal
    ///
    /// This is the core mechanism: edges strengthen when the user
    /// follows predicted paths, and weaken through temporal decay.
    /// Uses exponential moving average momentum for smooth adaptation.
    pub fn update_edge_weight(
        &self,
        edge_id: &str,
        feedback_signal: f64, // positive = reinforce, negative = weaken
    ) -> Result<SpectrumEdge, Box<dyn std::error::Error + Send + Sync>> {
        let now = Utc::now().to_rfc3339();

        // Fetch current edge state
        let mut stmt = self.conn.prepare(
            "SELECT id, source_id, target_id, relation, weight,
                    COALESCE(momentum, 0.0), COALESCE(reinforcements, 0),
                    COALESCE(last_reinforced, created_at), created_at
             FROM edges WHERE id = ?1",
        )?;

        let edge: SpectrumEdge = stmt
            .query_row(params![edge_id], |row| {
                Ok(SpectrumEdge {
                    id: row.get(0)?,
                    source_id: row.get(1)?,
                    target_id: row.get(2)?,
                    relation: row.get(3)?,
                    weight: row.get(4)?,
                    momentum: row.get(5)?,
                    reinforcements: row.get(6)?,
                    last_reinforced: row.get(7)?,
                    created_at: row.get(8)?,
                })
            })?;

        // Apply temporal decay since last reinforcement
        let decay = self.calculate_temporal_decay(&edge.last_reinforced);
        let decayed_weight = edge.weight * decay;

        // Compute new momentum (EMA of feedback signals)
        let new_momentum =
            MOMENTUM_ALPHA * feedback_signal + (1.0 - MOMENTUM_ALPHA) * edge.momentum;

        // Apply reinforcement delta scaled by signal strength
        let weight_delta = REINFORCEMENT_DELTA * feedback_signal;
        let new_weight = (decayed_weight + weight_delta).clamp(MIN_EDGE_WEIGHT, MAX_EDGE_WEIGHT);

        let new_reinforcements = edge.reinforcements + 1;

        // Persist updated edge
        self.conn.execute(
            "UPDATE edges SET weight = ?1, momentum = ?2, reinforcements = ?3, last_reinforced = ?4
             WHERE id = ?5",
            params![new_weight, new_momentum, new_reinforcements, now, edge_id],
        )?;

        // Log feedback signal for analytics
        let fb_id = Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO feedback (id, edge_id, signal, source, created_at)
             VALUES (?1, ?2, ?3, 'closed_loop', ?4)",
            params![fb_id, edge_id, feedback_signal, now],
        )?;

        Ok(SpectrumEdge {
            id: edge.id,
            source_id: edge.source_id,
            target_id: edge.target_id,
            relation: edge.relation,
            weight: new_weight,
            momentum: new_momentum,
            reinforcements: new_reinforcements,
            last_reinforced: now,
            created_at: edge.created_at,
        })
    }

    /// Get all edges connected to a node
    pub fn get_connections(
        &self,
        node_id: &str,
    ) -> Result<Vec<SpectrumEdge>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, source_id, target_id, relation, weight,
                    COALESCE(momentum, 0.0), COALESCE(reinforcements, 0),
                    COALESCE(last_reinforced, created_at), created_at
             FROM edges WHERE source_id = ?1 OR target_id = ?1
             ORDER BY weight DESC",
        )?;

        let edges = stmt
            .query_map(params![node_id], |row| {
                Ok(SpectrumEdge {
                    id: row.get(0)?,
                    source_id: row.get(1)?,
                    target_id: row.get(2)?,
                    relation: row.get(3)?,
                    weight: row.get(4)?,
                    momentum: row.get(5)?,
                    reinforcements: row.get(6)?,
                    last_reinforced: row.get(7)?,
                    created_at: row.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(edges)
    }

    /// Get all edges in the graph
    pub fn get_all_edges(
        &self,
    ) -> Result<Vec<SpectrumEdge>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, source_id, target_id, relation, weight,
                    COALESCE(momentum, 0.0), COALESCE(reinforcements, 0),
                    COALESCE(last_reinforced, created_at), created_at
             FROM edges ORDER BY weight DESC, id",
        )?;

        let edges = stmt
            .query_map([], |row| {
                Ok(SpectrumEdge {
                    id: row.get(0)?,
                    source_id: row.get(1)?,
                    target_id: row.get(2)?,
                    relation: row.get(3)?,
                    weight: row.get(4)?,
                    momentum: row.get(5)?,
                    reinforcements: row.get(6)?,
                    last_reinforced: row.get(7)?,
                    created_at: row.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(edges)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  QUERY INTENT — Graph-Aware Semantic Retrieval
    // ═══════════════════════════════════════════════════════════════════════

    /// Query the Spectrum Graph for nodes relevant to a parsed intent.
    /// Combines text matching, edge weight traversal, temporal boosting,
    /// and access frequency into a unified relevance score.
    pub fn query_intent(
        &self,
        raw_input: &str,
        intent_type: &str,
        entities: &[String],
    ) -> Result<Vec<IntentQueryResult>, Box<dyn std::error::Error + Send + Sync>> {
        self.query_intent_logged(raw_input, raw_input, intent_type, entities)
    }

    /// [`query_intent`] that searches with `raw_input` but records `log_input`
    /// in the intent log — a follow-up searches with the previous question in
    /// front, while the log keeps only what the user actually asked.
    pub fn query_intent_logged(
        &self,
        raw_input: &str,
        log_input: &str,
        intent_type: &str,
        entities: &[String],
    ) -> Result<Vec<IntentQueryResult>, Box<dyn std::error::Error + Send + Sync>> {
        let now = Utc::now().to_rfc3339();

        // Log this intent for pattern mining
        let log_id = Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO intent_log (id, raw_input, intent_type, matched_nodes, confidence, created_at)
             VALUES (?1, ?2, ?3, '[]', 0.0, ?4)",
            params![log_id, log_input, intent_type, now],
        )?;

        let search_terms = Self::search_terms(raw_input, entities);

        // Phase 1: Direct text match scoring
        // Up to 200 matches per term are read, newest first, so text indexed
        // later is not cut off by insertion order. Terms are weighted by how
        // rare they are: a word found in most nodes ("2026", "security") says
        // little, a rare one ("cve-2025-31324", "rsau/enable") says a lot.
        // With equally rare terms this keeps the old scale: 0.5 for the first
        // matching term, +0.2 for each further one.
        let mut stmt = self.conn.prepare(
            "SELECT id, label, content, node_type,
                    COALESCE(layer, 'context'), COALESCE(access_count, 0),
                    COALESCE(last_accessed, updated_at), created_at, updated_at
             FROM nodes WHERE (label LIKE ?1 OR content LIKE ?1)
               AND node_type NOT IN ('suggestion', 'doc_chunk_retired')
             ORDER BY updated_at DESC
             LIMIT 200",
        )?;
        let mut term_hits: Vec<Vec<SpectrumNode>> = Vec::with_capacity(search_terms.len());
        for term in &search_terms {
            let pattern = format!("%{}%", term);
            let nodes: Vec<SpectrumNode> = stmt
                .query_map(params![pattern], Self::search_row_to_node)?
                .collect::<Result<Vec<_>, _>>()?;
            term_hits.push(nodes);
        }
        drop(stmt);
        let total_nodes = self.conn.query_row(
            "SELECT COUNT(*) FROM nodes WHERE node_type NOT IN ('suggestion', 'doc_chunk_retired')",
            [],
            |row| row.get::<_, i64>(0),
        )? as f64;
        // A term that filled all 200 rows may match far more nodes: count it
        // (up to 20,000) so a word found almost everywhere weighs as common.
        let mut count_stmt = self.conn.prepare(
            "SELECT COUNT(*) FROM (SELECT 1 FROM nodes WHERE (label LIKE ?1 OR content LIKE ?1)
               AND node_type NOT IN ('suggestion', 'doc_chunk_retired') LIMIT 20000)",
        )?;
        let mut dfs: Vec<f64> = Vec::with_capacity(term_hits.len());
        for (term, hits) in search_terms.iter().zip(&term_hits) {
            let df = if hits.len() >= 200 {
                count_stmt.query_row(params![format!("%{}%", term)], |row| row.get::<_, i64>(0))? as f64
            } else {
                hits.len() as f64
            };
            dfs.push(df);
        }
        drop(count_stmt);
        let idf: Vec<f64> = dfs
            .iter()
            .map(|&df| (1.0 + (total_nodes - df + 0.5).max(0.0) / (df + 0.5)).ln())
            .collect();
        // Terms that are rare across the whole graph: in at most 5% of nodes.
        let rare_limit = (total_nodes * 0.05).max(3.0);
        let rare_terms: Vec<String> = search_terms
            .iter()
            .zip(&dfs)
            .filter(|(_, &df)| df > 0.0 && df <= rare_limit)
            .map(|(term, _)| term.to_lowercase())
            .collect();
        let max_idf = idf.iter().cloned().fold(0.0_f64, f64::max);

        let mut results: Vec<IntentQueryResult> = Vec::new();
        let mut index_of: HashMap<String, usize> = HashMap::new();
        for (nodes, term_idf) in term_hits.into_iter().zip(idf) {
            let weight = if max_idf > 0.0 { term_idf / max_idf } else { 1.0 };
            for node in nodes {
                if let Some(&i) = index_of.get(&node.id) {
                    // Boost existing result for multi-term match
                    results[i].relevance_score += 0.2 * weight;
                    continue;
                }
                let temporal_boost = self.calculate_temporal_boost(&node.updated_at);
                let access_boost = (node.access_count as f64).ln().max(0.0) * 0.05;
                index_of.insert(node.id.clone(), results.len());
                results.push(IntentQueryResult {
                    relevance_score: 0.3 + 0.2 * weight + access_boost,
                    path_strength: 0.0,
                    temporal_boost,
                    node,
                });
            }
        }

        // Phase 2: Graph traversal — boost nodes connected to matched nodes via strong edges.
        // Start from the strongest keyword matches only; there can be hundreds.
        let mut ranked: Vec<(f64, String)> = results.iter().map(|r| (r.relevance_score, r.node.id.clone())).collect();
        ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let matched_ids: Vec<String> = ranked.into_iter().take(60).map(|(_, id)| id).collect();
        for mid in &matched_ids {
            let edges = self.get_connections(mid)?;
            for edge in &edges {
                let neighbor_id = if edge.source_id == *mid {
                    &edge.target_id
                } else {
                    &edge.source_id
                };

                // Apply temporal decay to edge weight
                let decay = self.calculate_temporal_decay(&edge.last_reinforced);
                let effective_weight = edge.weight * decay;
                // Edges between a document and its chunks only record where text
                // sits. Full strength let a long document whose chunks share
                // common words lift itself over a precise match elsewhere.
                let structural = matches!(edge.relation.as_str(), "has_chunk" | "next_chunk");
                let factor = if structural { 0.05 } else { 0.3 };

                if let Some(&i) = index_of.get(neighbor_id) {
                    results[i].path_strength += effective_weight * factor;
                } else if effective_weight > 0.3 && !structural {
                    // Pull in strongly connected neighbors not yet in results
                    if let Ok(Some(neighbor)) = self.get_node_without_access(neighbor_id) {
                        if matches!(neighbor.node_type.as_str(), "suggestion" | "doc_chunk_retired") { continue; }
                        let temporal_boost = self.calculate_temporal_boost(&neighbor.updated_at);
                        index_of.insert(neighbor.id.clone(), results.len());
                        results.push(IntentQueryResult {
                            relevance_score: 0.2,
                            path_strength: effective_weight * 0.3,
                            temporal_boost,
                            node: neighbor,
                        });
                    }
                }
            }
        }

        // Phase 3: Compute final scores and sort
        for r in &mut results {
            r.relevance_score = r.relevance_score + r.path_strength + r.temporal_boost * 0.1;
        }
        results.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Phase 4: in a large graph, notes linked to each other can outrank the
        // one document passage that holds the rare term a question is about
        // ("cve-2025-31324", "rsau/enable"). Those passages are the evidence,
        // so the best few go first, before the cut to 20.
        if !rare_terms.is_empty() {
            let pinned: Vec<IntentQueryResult> = self
                .query_doc_chunks(raw_input, 12)?
                .into_iter()
                .filter(|p| {
                    let text = format!("{}\n{}", p.node.label, p.node.content).to_lowercase();
                    rare_terms.iter().any(|term| text.contains(term.as_str()))
                })
                .take(4)
                .collect();
            if !pinned.is_empty() {
                let top = results.first().map(|r| r.relevance_score).unwrap_or(0.0);
                let n = pinned.len();
                for (rank, mut passage) in pinned.into_iter().enumerate() {
                    let score = top + 0.05 * (n - rank) as f64;
                    if let Some(existing) = results.iter_mut().find(|r| r.node.id == passage.node.id) {
                        existing.relevance_score = existing.relevance_score.max(score);
                    } else {
                        passage.relevance_score = passage.relevance_score.max(score);
                        results.push(passage);
                    }
                }
                results.sort_by(|a, b| {
                    b.relevance_score
                        .partial_cmp(&a.relevance_score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
        }
        results.truncate(20);

        // Update intent log with matched node IDs
        let matched: Vec<String> = results.iter().map(|r| r.node.id.clone()).collect();
        let matched_json = serde_json::to_string(&matched).unwrap_or_default();
        let avg_conf = if results.is_empty() {
            0.0
        } else {
            results.iter().map(|r| r.relevance_score).sum::<f64>() / results.len() as f64
        };
        self.conn.execute(
            "UPDATE intent_log SET matched_nodes = ?1, confidence = ?2 WHERE id = ?3",
            params![matched_json, avg_conf, log_id],
        )?;

        Ok(results)
    }

    /// The words of a question worth searching for: entities first, then words
    /// of four characters or more that are not stop words, with punctuation
    /// trimmed from both ends. A pasted page can hold hundreds of words; the
    /// longest 24 carry the most specific meaning and keep the scan bounded.
    pub(crate) fn search_terms(raw_input: &str, entities: &[String]) -> Vec<String> {
        let mut search_terms: Vec<String> = entities.to_vec();
        // Filter: only words ≥ 4 chars and not in stop list (avoids noisy matches)
        let stop_words: &[&str] = &[
            "what", "when", "where", "which", "whom", "whose", "that", "this",
            "these", "those", "there", "their", "about", "after", "again",
            "been", "before", "being", "between", "both", "could", "does",
            "doing", "down", "each", "from", "have", "here", "just", "know",
            "like", "make", "many", "more", "most", "much", "must", "need",
            "only", "other", "over", "same", "should", "some", "such", "take",
            "tell", "than", "them", "then", "they", "very", "want", "well",
            "were", "will", "with", "would", "your", "also", "been", "came",
            "come", "even", "ever", "every", "give", "goes", "going", "gone",
            "good", "great", "help", "into", "keep", "last", "long", "look",
            "made", "might", "move", "next", "once", "open", "part", "play",
            "please", "point", "right", "show", "still", "think", "thought",
            "time", "turn", "under", "upon", "used", "using", "went", "work",
        ];
        for word in raw_input.split_whitespace() {
            // Drop punctuation around a word ("CVE-2025-31324?", "(rsau/enable)")
            // so the last word of a question still matches; inner characters stay.
            let lower = word
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            // Require minimum 4 chars AND not a stop word
            if lower.len() >= 4
                && !stop_words.contains(&lower.as_str())
                && !search_terms.contains(&lower)
            {
                search_terms.push(lower);
            }
        }
        if search_terms.len() > 24 {
            search_terms.sort_by_key(|a| std::cmp::Reverse(a.chars().count()));
            search_terms.truncate(24);
        }
        search_terms
    }

    fn search_row_to_node(row: &rusqlite::Row<'_>) -> rusqlite::Result<SpectrumNode> {
        Ok(SpectrumNode {
            id: row.get(0)?,
            label: row.get(1)?,
            content: row.get(2)?,
            node_type: row.get(3)?,
            layer: row.get(4)?,
            access_count: row.get(5)?,
            last_accessed: row.get(6)?,
            created_at: row.get(7)?,
            updated_at: row.get(8)?,
            connections: vec![],
        })
    }

    /// Document passages (doc_chunk nodes) ranked for a question. The term
    /// weighting matches `query_intent`, but only passages are searched and
    /// rarity is measured among passages, so a large graph of notes, entities
    /// and suggestions cannot push them out before they are ranked.
    pub fn query_doc_chunks(
        &self,
        raw_input: &str,
        limit: usize,
    ) -> Result<Vec<IntentQueryResult>, Box<dyn std::error::Error + Send + Sync>> {
        let terms = Self::search_terms(raw_input, &[]);
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let total = self.conn.query_row(
            "SELECT COUNT(*) FROM nodes WHERE node_type = 'doc_chunk'",
            [],
            |row| row.get::<_, i64>(0),
        )? as f64;
        let mut stmt = self.conn.prepare(
            "SELECT id, label, content, node_type,
                    COALESCE(layer, 'context'), COALESCE(access_count, 0),
                    COALESCE(last_accessed, updated_at), created_at, updated_at
             FROM nodes WHERE node_type = 'doc_chunk' AND (label LIKE ?1 OR content LIKE ?1)
             ORDER BY updated_at DESC
             LIMIT 400",
        )?;
        let mut term_hits: Vec<Vec<SpectrumNode>> = Vec::with_capacity(terms.len());
        for term in &terms {
            let nodes: Vec<SpectrumNode> = stmt
                .query_map(params![format!("%{}%", term)], Self::search_row_to_node)?
                .collect::<Result<Vec<_>, _>>()?;
            term_hits.push(nodes);
        }
        drop(stmt);
        let idf: Vec<f64> = term_hits
            .iter()
            .map(|hits| {
                let df = hits.len() as f64;
                (1.0 + (total - df + 0.5).max(0.0) / (df + 0.5)).ln()
            })
            .collect();
        let max_idf = idf.iter().cloned().fold(0.0_f64, f64::max);
        let mut results: Vec<IntentQueryResult> = Vec::new();
        let mut index_of: HashMap<String, usize> = HashMap::new();
        for (nodes, term_idf) in term_hits.into_iter().zip(idf) {
            let weight = if max_idf > 0.0 { term_idf / max_idf } else { 1.0 };
            for node in nodes {
                if let Some(&i) = index_of.get(&node.id) {
                    results[i].relevance_score += 0.2 * weight;
                    continue;
                }
                let temporal_boost = self.calculate_temporal_boost(&node.updated_at);
                let access_boost = (node.access_count as f64).ln().max(0.0) * 0.05;
                index_of.insert(node.id.clone(), results.len());
                results.push(IntentQueryResult {
                    relevance_score: 0.3 + 0.2 * weight + access_boost,
                    path_strength: 0.0,
                    temporal_boost,
                    node,
                });
            }
        }
        for r in &mut results {
            r.relevance_score += r.temporal_boost * 0.1;
        }
        results.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results.truncate(limit);
        Ok(results)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  DEDUPLICATE NODES — Consolidate identical knowledge fragments
    // ═══════════════════════════════════════════════════════════════════════

    /// Consolidate exact label, type, content and layer duplicates atomically.
    /// Keeps the oldest identity and re-points relationships. Distinct content
    /// (including document paths/source metadata) is never discarded. Historical
    /// suggestion records are retained unchanged, not cleaned up automatically.
    pub fn deduplicate_nodes(
        &self,
    ) -> Result<u32, Box<dyn std::error::Error + Send + Sync>> {
        let tx = self.conn.unchecked_transaction()?;
        let mut stmt = tx.prepare(
            "SELECT label, node_type, content, layer
             FROM nodes
             WHERE node_type != 'suggestion'
             GROUP BY label, node_type, content, layer
             HAVING COUNT(*) > 1
             ORDER BY label, node_type, content, layer",
        )?;

        let dup_groups: Vec<(String, String, String, String)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut total_merged: u32 = 0;

        for (label, node_type, content, layer) in &dup_groups {
            // Get all nodes in this group, oldest first
            let mut grp = tx.prepare(
                "SELECT id, COALESCE(access_count, 0)
                 FROM nodes
                 WHERE label = ?1 AND node_type = ?2 AND content = ?3 AND layer = ?4
                 ORDER BY created_at ASC, id",
            )?;

            let members: Vec<(String, u32)> = grp
                .query_map(params![label, node_type, content, layer], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, u32>(1)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            if members.len() < 2 {
                continue;
            }

            let keeper_id = &members[0].0;
            let mut total_access: u32 = members[0].1;

            for dup in &members[1..] {
                let dup_id = &dup.0;
                total_access = total_access.checked_add(dup.1)
                    .ok_or("Cannot consolidate graph nodes: access count overflow")?;

                // Only relationships between the identities being consolidated
                // become redundant self-loops. Preserve unrelated self-edges.
                tx.execute(
                    "DELETE FROM edges
                     WHERE (source_id = ?1 AND target_id = ?2)
                        OR (source_id = ?2 AND target_id = ?1)",
                    params![keeper_id, dup_id],
                )?;

                // Re-point edges from duplicate → keeper
                tx.execute(
                    "UPDATE edges SET source_id = ?1 WHERE source_id = ?2",
                    params![keeper_id, dup_id],
                )?;
                tx.execute(
                    "UPDATE edges SET target_id = ?1 WHERE target_id = ?2",
                    params![keeper_id, dup_id],
                )?;

                // Delete the duplicate node
                tx.execute("DELETE FROM nodes WHERE id = ?1", params![dup_id])?;
                total_merged += 1;
            }

            // Update keeper with merged access count
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "UPDATE nodes SET access_count = ?1, updated_at = ?2 WHERE id = ?3",
                params![total_access, now, keeper_id],
            )?;
        }

        tx.commit()?;
        Ok(total_merged)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  ANTICIPATE NEEDS — Predictive Intent Engine
    // ═══════════════════════════════════════════════════════════════════════

    /// Analyze graph patterns to predict what the user might need next.
    /// Uses: recent intent history, high-momentum edges, access patterns,
    /// and temporal clustering to generate anticipatory suggestions.
    pub fn anticipate_needs(
        &self,
    ) -> Result<Vec<AnticipatedNeed>, Box<dyn std::error::Error + Send + Sync>> {
        let mut needs: Vec<AnticipatedNeed> = Vec::new();

        // Strategy 1: High-momentum edges indicate emerging interests
        // Skip edges where source and target have the same label (duplicates)
        let mut stmt = self.conn.prepare(
            "SELECT e.id, e.source_id, e.target_id, e.relation, e.weight,
                    COALESCE(e.momentum, 0.0), COALESCE(e.reinforcements, 0),
                    ns.label AS source_label, ns.node_type AS source_type,
                    nt.label AS target_label, nt.node_type AS target_type
             FROM edges e
             JOIN nodes ns ON e.source_id = ns.id
             JOIN nodes nt ON e.target_id = nt.id
             WHERE COALESCE(e.momentum, 0.0) > 0.1
               AND ns.node_type != 'suggestion' AND nt.node_type != 'suggestion'
               AND ns.label != nt.label
               AND SUBSTR(LOWER(ns.label), 1, 40) != SUBSTR(LOWER(nt.label), 1, 40)
             ORDER BY COALESCE(e.momentum, 0.0) DESC LIMIT 8",
        )?;

        let momentum_edges: Vec<MomentumEdgeRecord> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(7)?,  // source_label
                    row.get::<_, String>(8)?,  // source_type
                    row.get::<_, String>(9)?,  // target_label
                    row.get::<_, String>(10)?, // target_type
                    row.get::<_, f64>(4)?,     // weight
                    row.get::<_, f64>(5)?,     // momentum
                    row.get::<_, String>(1)?,  // source_id
                    row.get::<_, String>(2)?,  // target_id
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (src_label, src_type, tgt_label, tgt_type, weight, momentum, src_id, tgt_id) in
            &momentum_edges
        {
            // Skip if both labels are near-identical (truncated duplicates)
            let src_norm = src_label.to_lowercase().chars().take(40).collect::<String>();
            let tgt_norm = tgt_label.to_lowercase().chars().take(40).collect::<String>();
            if src_norm == tgt_norm {
                continue;
            }
            // Skip if we already have a suggestion about this pair
            let already_seen = needs.iter().any(|n| {
                n.related_nodes.contains(src_id) && n.related_nodes.contains(tgt_id)
            });
            if already_seen {
                continue;
            }

            needs.push(AnticipatedNeed {
                suggestion: format!(
                    "Growing connection between \"{}\" and \"{}\" (momentum: {:.2})",
                    src_label, tgt_label, momentum
                ),
                facet: tgt_type.clone(),
                confidence: (*momentum * 0.5 + *weight * 0.1).min(0.95),
                related_nodes: vec![src_id.clone(), tgt_id.clone()],
                reasoning: format!(
                    "Edge weight {:.2} with momentum {:.2} suggests increasing relevance between {} and {} facets",
                    weight, momentum, src_type, tgt_type
                ),
            });
        }

        // Strategy 2: Recently accessed but unconnected nodes may need linking
        let mut stmt2 = self.conn.prepare(
            "SELECT n.id, n.label, n.node_type, COALESCE(n.access_count, 0)
             FROM nodes n
             WHERE COALESCE(n.access_count, 0) > 2
               AND n.node_type != 'suggestion'
               AND n.id NOT IN (SELECT source_id FROM edges UNION SELECT target_id FROM edges)
             ORDER BY COALESCE(n.access_count, 0) DESC LIMIT 3",
        )?;

        let orphan_nodes: Vec<(String, String, String, u32)> = stmt2
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, u32>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (id, label, node_type, access_count) in &orphan_nodes {
            needs.push(AnticipatedNeed {
                suggestion: format!(
                    "\"{}\" is frequently accessed ({} times) but has no connections — consider linking it",
                    label, access_count
                ),
                facet: node_type.clone(),
                confidence: (*access_count as f64 * 0.1).min(0.8),
                related_nodes: vec![id.clone()],
                reasoning: format!(
                    "Node accessed {} times without graph connections suggests missing relationships",
                    access_count
                ),
            });
        }

        // Strategy 3: Recent intent patterns — detect repeated intent types
        let mut stmt3 = self.conn.prepare(
            "SELECT intent_type, COUNT(*) as cnt
             FROM intent_log
             WHERE created_at > datetime('now', '-7 days')
             GROUP BY intent_type
             ORDER BY cnt DESC LIMIT 3",
        )?;

        let intent_patterns: Vec<(String, u32)> = stmt3
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (intent_type, count) in &intent_patterns {
            if *count > 3 {
                needs.push(AnticipatedNeed {
                    suggestion: format!(
                        "You've been doing a lot of \"{}\" lately ({} times this week). Need help organizing?",
                        intent_type, count
                    ),
                    facet: "meta".to_string(),
                    confidence: (*count as f64 * 0.05).min(0.85),
                    related_nodes: vec![],
                    reasoning: format!(
                        "Pattern: {} '{}' intents in the past 7 days indicates focused activity",
                        count, intent_type
                    ),
                });
            }
        }

        // Sort by confidence descending
        needs.sort_by(|a, b| {
            b.confidence
                .partial_cmp(&a.confidence)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        needs.truncate(10);

        Ok(needs)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  PROACTIVE SUGGESTIONS — Human-friendly actionable cards (Phase 1)
    // ═══════════════════════════════════════════════════════════════════════

    /// Generate 2-3 proactive, structured suggestions based on graph patterns.
    /// Returns transient cards with one-click action intents. This is read-only:
    /// polling never persists cards or treats earlier suggestions as evidence.
    pub fn generate_proactive_suggestions(
        &self,
    ) -> Result<Vec<ProactiveSuggestion>, Box<dyn std::error::Error + Send + Sync>> {
        let mut suggestions: Vec<ProactiveSuggestion> = Vec::new();

        // ── Strategy 1: High-momentum edges — trending connections ──
        let mut stmt = self.conn.prepare(
            "SELECT ns.label, ns.node_type, nt.label, nt.node_type,
                    e.weight, COALESCE(e.momentum, 0.0) AS mom
             FROM edges e
             JOIN nodes ns ON e.source_id = ns.id
             JOIN nodes nt ON e.target_id = nt.id
             WHERE COALESCE(e.momentum, 0.0) > 0.08
               AND ns.node_type != 'suggestion' AND nt.node_type != 'suggestion'
               AND ns.label != nt.label
               AND SUBSTR(LOWER(ns.label), 1, 40) != SUBSTR(LOWER(nt.label), 1, 40)
             ORDER BY mom DESC LIMIT 6",
        )?;

        let high_momentum: Vec<(String, String, String, String, f64, f64)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, f64>(4)?,
                    row.get::<_, f64>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (src, src_type, tgt, _tgt_type, w, m) in &high_momentum {
            // Skip near-identical labels (truncated duplicates)
            let src_norm: String = src.to_lowercase().chars().take(40).collect();
            let tgt_norm: String = tgt.to_lowercase().chars().take(40).collect();
            if src_norm == tgt_norm {
                continue;
            }
            let (text, action, icon) = match src_type.as_str() {
                "work" => (
                    format!("Your \"{}\" ↔ \"{}\" connection is growing fast", src, tgt),
                    format!("Summarize my recent progress on \"{}\" and how it relates to \"{}\"", src, tgt),
                    "📈".to_string(),
                ),
                "health" => (
                    format!("\"{}\" and \"{}\" are linked in your health data", src, tgt),
                    format!("Suggest a wellness routine connecting \"{}\" and \"{}\"", src, tgt),
                    "💪".to_string(),
                ),
                "finance" => (
                    format!("\"{}\" and \"{}\" are trending together", src, tgt),
                    format!("Give me a quick budget check for \"{}\" and \"{}\"", src, tgt),
                    "💰".to_string(),
                ),
                "learning" => (
                    format!("Your learning in \"{}\" connects to \"{}\"", src, tgt),
                    format!("Create a deeper study plan connecting \"{}\" and \"{}\"", src, tgt),
                    "📚".to_string(),
                ),
                _ => (
                    format!("\"{}\" and \"{}\" are becoming strongly linked", src, tgt),
                    format!("Explore how \"{}\" and \"{}\" are connected and what I should do next", src, tgt),
                    "🔗".to_string(),
                ),
            };
            let confidence = (*w / MAX_EDGE_WEIGHT).clamp(0.3, 1.0) * 0.7
                + (*m).min(1.0) * 0.3;
            suggestions.push(ProactiveSuggestion {
                id: String::new(), // Stable display identity assigned below.
                text,
                action_intent: action,
                icon,
                category: "momentum".to_string(),
                confidence: (confidence * 100.0).round() / 100.0,
            });
        }

        // ── Strategy 2: Repeated intent patterns — habit detection ──
        let mut stmt2 = self.conn.prepare(
            "SELECT intent_type, COUNT(*) as cnt
             FROM intent_log
             WHERE created_at > datetime('now', '-3 days')
             GROUP BY intent_type
             ORDER BY cnt DESC LIMIT 2",
        )?;

        let patterns: Vec<(String, u32)> = stmt2
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (intent_type, count) in &patterns {
            if *count >= 3 && suggestions.len() < 3 {
                let (text, action, icon) = match intent_type.as_str() {
                    "task" | "work" => (
                        format!("You've had {} work intents in 3 days", count),
                        "Organize my current priorities and suggest what to focus on next".to_string(),
                        "📋".to_string(),
                    ),
                    "question" | "learning" => (
                        format!("Research streak — {} queries recently", count),
                        "Create a summary of everything I've been researching recently".to_string(),
                        "🔬".to_string(),
                    ),
                    "creative" => (
                        format!("Creative streak! {} creative intents", count),
                        "Capture and organize all my recent creative ideas into a coherent plan".to_string(),
                        "🎨".to_string(),
                    ),
                    _ => (
                        format!("Active with \"{}\" — {} times recently", intent_type, count),
                        format!("Help me organize my recent activity around \"{}\"", intent_type),
                        "⚡".to_string(),
                    ),
                };
                suggestions.push(ProactiveSuggestion {
                    id: String::new(),
                    text,
                    action_intent: action,
                    icon,
                    category: "patterns".to_string(),
                    confidence: (0.5 + (*count as f64 * 0.08).min(0.45)),
                });
            }
        }

        // ── Strategy 3: Orphan nodes — unconnected but frequently accessed ──
        let mut stmt3 = self.conn.prepare(
            "SELECT n.label, n.node_type, COALESCE(n.access_count, 0) as ac
             FROM nodes n
             WHERE COALESCE(n.access_count, 0) > 2
               AND n.node_type != 'suggestion'
               AND n.id NOT IN (SELECT source_id FROM edges UNION SELECT target_id FROM edges)
             ORDER BY ac DESC LIMIT 1",
        )?;

        let orphans: Vec<(String, String, u32)> = stmt3
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u32>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (label, _ntype, ac) in &orphans {
            if suggestions.len() < 3 {
                suggestions.push(ProactiveSuggestion {
                    id: String::new(),
                    text: format!("\"{}\" keeps coming up but isn't connected", label),
                    action_intent: format!("Find connections between \"{}\" and my other knowledge, then link them", label),
                    icon: "🧩".to_string(),
                    category: "connections".to_string(),
                    confidence: (0.4 + (*ac as f64 * 0.05).min(0.4)),
                });
            }
        }

        // ── Strategy 4: Most-accessed node — suggest review ──
        if suggestions.len() < 3 {
            let mut stmt4 = self.conn.prepare(
                "SELECT label, node_type, access_count
                 FROM nodes
                 WHERE access_count > 5
                   AND node_type != 'suggestion'
                 ORDER BY access_count DESC LIMIT 1",
            )?;
            let top_node: Vec<(String, String, u32)> = stmt4
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u32>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            for (label, _ntype, ac) in &top_node {
                if suggestions.len() < 3 {
                    suggestions.push(ProactiveSuggestion {
                        id: String::new(),
                        text: format!("\"{}\" is your most active topic ({} accesses)", label, ac),
                        action_intent: format!("Give me an overview of everything I know about \"{}\" and suggest next steps", label),
                        icon: "⭐".to_string(),
                        category: "habits".to_string(),
                        confidence: (0.6 + (*ac as f64 * 0.02).min(0.35)),
                    });
                }
            }
        }

        // ── Final dedup: remove suggestions with near-identical text ──
        let mut seen_texts: Vec<String> = Vec::new();
        suggestions.retain(|s| {
            let norm: String = s.text.to_lowercase().chars().take(50).collect();
            if seen_texts.iter().any(|t| t == &norm) {
                false
            } else {
                seen_texts.push(norm);
                true
            }
        });

        suggestions.truncate(3);
        // A repeated card retains its UI identity even if confidence or counts
        // change. No ID or card is written back to the knowledge store.
        for suggestion in &mut suggestions {
            use sha2::{Digest, Sha256};
            let identity = serde_json::to_vec(&(&suggestion.category, &suggestion.action_intent))?;
            suggestion.id = format!("suggestion-{:x}", Sha256::digest(identity));
        }
        Ok(suggestions)
    }

    /// Strengthen edges between nodes whose labels fuzzy-match any of the given keywords.
    /// Called automatically after each intent to make the graph react in real-time.
    /// Returns the number of edges strengthened.
    pub fn strengthen_related_edges(
        &self,
        keywords: &[String],
    ) -> Result<u32, Box<dyn std::error::Error + Send + Sync>> {
        if keywords.is_empty() {
            return Ok(0);
        }

        let now = Utc::now().to_rfc3339();
        let mut strengthened = 0u32;

        // Find node IDs whose labels contain any keyword (case-insensitive)
        let mut matching_ids: Vec<String> = Vec::new();
        for kw in keywords {
            let pattern = format!("%{}%", kw.to_lowercase());
            let mut stmt = self.conn.prepare(
                "SELECT id FROM nodes WHERE LOWER(label) LIKE ?1 LIMIT 10",
            )?;
            let ids: Vec<String> = stmt
                .query_map(params![pattern], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            matching_ids.extend(ids);
        }

        matching_ids.sort();
        matching_ids.dedup();

        if matching_ids.len() < 2 {
            return Ok(0);
        }

        // Reinforce all edges between matching nodes with a gentle signal
        let signal = 0.3_f64; // gentle reinforcement
        for i in 0..matching_ids.len() {
            for j in (i + 1)..matching_ids.len() {
                let mut stmt = self.conn.prepare(
                    "SELECT id, weight, COALESCE(momentum, 0.0), COALESCE(reinforcements, 0)
                     FROM edges
                     WHERE (source_id = ?1 AND target_id = ?2)
                        OR (source_id = ?2 AND target_id = ?1)",
                )?;

                let edges: Vec<(String, f64, f64, u32)> = stmt
                    .query_map(params![&matching_ids[i], &matching_ids[j]], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, f64>(1)?,
                            row.get::<_, f64>(2)?,
                            row.get::<_, u32>(3)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;

                for (edge_id, weight, momentum, reinforcements) in &edges {
                    let new_momentum =
                        MOMENTUM_ALPHA * signal + (1.0 - MOMENTUM_ALPHA) * momentum;
                    let new_weight =
                        (weight + REINFORCEMENT_DELTA * signal).clamp(MIN_EDGE_WEIGHT, MAX_EDGE_WEIGHT);
                    let new_reinforcements = reinforcements + 1;

                    self.conn.execute(
                        "UPDATE edges SET weight = ?1, momentum = ?2, reinforcements = ?3, last_reinforced = ?4
                         WHERE id = ?5",
                        params![new_weight, new_momentum, new_reinforcements, now, edge_id],
                    )?;
                    strengthened += 1;
                }
            }
        }

        Ok(strengthened)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  GRAPH SNAPSHOT — Full Graph for Visualization
    // ═══════════════════════════════════════════════════════════════════════

    /// Read nodes, relationships and metrics from the same SQLite snapshot.
    /// Other connections may ingest knowledge concurrently in WAL mode; keeping
    /// these reads together prevents exports with missing relationship endpoints.
    pub fn get_full_graph(&self) -> Result<GraphSnapshot, Box<dyn std::error::Error + Send + Sync>> {
        let tx = self.conn.unchecked_transaction()?;
        let nodes = self.get_all_nodes()?;
        let edges = self.get_all_edges()?;
        let stats = self.get_metrics()?;
        tx.commit()?;

        Ok(GraphSnapshot {
            nodes,
            edges,
            stats,
        })
    }

    /// Compute extended graph metrics
    pub fn get_metrics(&self) -> Result<GraphMetrics, Box<dyn std::error::Error + Send + Sync>> {
        let node_count: usize =
            self.conn
                .query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))?;
        let edge_count: usize =
            self.conn
                .query_row("SELECT COUNT(*) FROM edges", [], |row| row.get(0))?;

        let avg_edge_weight: f64 = self
            .conn
            .query_row(
                "SELECT COALESCE(AVG(weight), 0.0) FROM edges",
                [],
                |row| row.get(0),
            )?;

        let strongest_edge_weight: f64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(weight), 0.0) FROM edges",
                [],
                |row| row.get(0),
            )?;

        // Facet distribution
        let mut stmt = self
            .conn
            .prepare("SELECT node_type, COUNT(*) FROM nodes GROUP BY node_type")?;
        let facet_distribution: HashMap<String, usize> = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?))
            })?
            .filter_map(|r| r.ok())
            .collect();

        // Most connected node
        let most_connected_node: Option<String> = self
            .conn
            .query_row(
                "SELECT n.label FROM nodes n
                 LEFT JOIN (
                     SELECT source_id AS nid, COUNT(*) AS c FROM edges GROUP BY source_id
                     UNION ALL
                     SELECT target_id AS nid, COUNT(*) AS c FROM edges GROUP BY target_id
                 ) ec ON n.id = ec.nid
                 GROUP BY n.id
                 ORDER BY COALESCE(SUM(ec.c), 0) DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .ok();

        // Graph density = edges / (nodes * (nodes - 1) / 2)
        let max_edges = if node_count > 1 {
            node_count * (node_count - 1) / 2
        } else {
            1
        };
        let graph_density = edge_count as f64 / max_edges as f64;

        Ok(GraphMetrics {
            node_count,
            edge_count,
            avg_edge_weight,
            strongest_edge_weight,
            facet_distribution,
            most_connected_node,
            graph_density,
        })
    }

    /// Get basic stats (backwards compatible)
    pub fn stats(&self) -> Result<(usize, usize), Box<dyn std::error::Error + Send + Sync>> {
        let node_count: usize =
            self.conn
                .query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))?;
        let edge_count: usize =
            self.conn
                .query_row("SELECT COUNT(*) FROM edges", [], |row| row.get(0))?;
        Ok((node_count, edge_count))
    }

    /// Clear all nodes and edges from the Spectrum Graph
    /// Returns the count of deleted nodes and edges.
    pub fn clear_graph(&self) -> Result<(usize, usize), Box<dyn std::error::Error + Send + Sync>> {
        let (nodes, edges) = self.stats()?;
        self.conn.execute("DELETE FROM edges", [])?;
        self.conn.execute("DELETE FROM nodes", [])?;
        Ok((nodes, edges))
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  INTERNAL HELPERS — Temporal Decay & Boosting
    // ═══════════════════════════════════════════════════════════════════════

    /// Calculate temporal decay factor for an edge based on time since last reinforcement
    fn calculate_temporal_decay(&self, last_reinforced: &str) -> f64 {
        if last_reinforced.is_empty() {
            return 0.9; // Default for edges without reinforcement timestamps
        }
        match last_reinforced.parse::<DateTime<Utc>>() {
            Ok(dt) => {
                let days_elapsed = (Utc::now() - dt).num_hours() as f64 / 24.0;
                (1.0 - WEIGHT_DECAY_PER_DAY * days_elapsed).max(0.1)
            }
            Err(_) => 0.9,
        }
    }

    /// Calculate temporal relevance boost for a node based on recency
    fn calculate_temporal_boost(&self, updated_at: &str) -> f64 {
        match updated_at.parse::<DateTime<Utc>>() {
            Ok(dt) => {
                let hours_elapsed = (Utc::now() - dt).num_hours() as f64;
                // Exponential decay with configurable half-life
                (0.5_f64).powf(hours_elapsed / TEMPORAL_HALF_LIFE_HOURS)
            }
            Err(_) => 0.1,
        }
    }

    /// Get a node without incrementing access count (internal use only)
    /// Cosine nearest neighbours among document passages only (`doc_chunk`;
    /// retired chunks and every other node type are excluded).
    pub fn vector_search_doc_chunks(
        &self,
        query_embedding: &[f64],
        top_k: usize,
    ) -> Result<Vec<(String, f64)>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, embedding FROM nodes WHERE embedding IS NOT NULL AND node_type = 'doc_chunk'",
        )?;
        let mut results: Vec<(String, f64)> = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)))?
            .filter_map(|r| r.ok())
            .filter_map(|(id, bytes)| {
                if bytes.is_empty() {
                    return None;
                }
                let (chunks, _) = bytes.as_chunks::<8>();
                let embedding: Vec<f64> = chunks.iter().map(|c| f64::from_le_bytes(*c)).collect();
                (embedding.len() == query_embedding.len())
                    .then(|| (id, cosine_similarity(query_embedding, &embedding)))
            })
            .collect();
        results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(top_k);
        Ok(results)
    }

    /// Library retrieval: keyword passages (`query_doc_chunks`) fused with the
    /// question's semantic neighbours by reciprocal rank. Keyword ranking alone
    /// is diluted once thousands of chunks share a vocabulary (on a fed graph it
    /// found the expected SAP pack passage for 36/39 eval questions; fused,
    /// 39/39). Without an embedding this is exactly `query_doc_chunks`.
    pub fn query_doc_chunks_hybrid(
        &self,
        raw_input: &str,
        limit: usize,
        query_embedding: Option<&[f64]>,
    ) -> Result<Vec<IntentQueryResult>, Box<dyn std::error::Error + Send + Sync>> {
        let Some(qe) = query_embedding else {
            return self.query_doc_chunks(raw_input, limit);
        };
        if limit == 0 {
            return Ok(Vec::new());
        }
        let pool = limit.saturating_mul(3);
        let keyword = self.query_doc_chunks(raw_input, pool)?;
        let semantic: Vec<(String, f64)> = self
            .vector_search_doc_chunks(qe, pool)?
            .into_iter()
            .filter(|(_, sim)| *sim >= LIBRARY_SEMANTIC_FLOOR)
            .collect();

        let mut fused: HashMap<String, f64> = HashMap::new();
        for (rank, hit) in keyword.iter().enumerate() {
            *fused.entry(hit.node.id.clone()).or_default() += 1.0 / (RRF_K + rank as f64 + 1.0);
        }
        for (rank, (id, _)) in semantic.iter().enumerate() {
            *fused.entry(id.clone()).or_default() += 1.0 / (RRF_K + rank as f64 + 1.0);
        }
        let mut ranked: Vec<(String, f64)> = fused.into_iter().collect();
        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0))
        });

        let mut keyword_by_id: HashMap<String, IntentQueryResult> =
            keyword.into_iter().map(|hit| (hit.node.id.clone(), hit)).collect();
        let mut results = Vec::with_capacity(limit);
        for (id, score) in ranked {
            if results.len() == limit {
                break;
            }
            let hit = match keyword_by_id.remove(&id) {
                Some(mut hit) => {
                    hit.relevance_score = score;
                    hit
                }
                None => match self.get_node_without_access(&id)? {
                    Some(node) => IntentQueryResult { relevance_score: score, path_strength: 0.0, temporal_boost: 0.0, node },
                    None => continue,
                },
            };
            results.push(hit);
        }
        Ok(results)
    }

    /// How many nodes the embedding backfill would still have to embed (same
    /// selection as `nodes_missing_embedding`).
    pub fn count_nodes_missing_embedding(&self) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM nodes
             WHERE (embedding IS NULL OR length(embedding) = 0)
               AND node_type NOT IN ('suggestion', 'doc_chunk_retired')",
            [],
            |row| row.get(0),
        )?;
        Ok(n as usize)
    }

    /// Dimension of the vectors already stored in this graph (None when empty).
    /// New vectors must match it, or cosine search would compare unlike spaces.
    pub fn stored_embedding_dimension(&self) -> Result<Option<usize>, Box<dyn std::error::Error + Send + Sync>> {
        let bytes: Option<i64> = self.conn.query_row(
            "SELECT length(embedding) FROM nodes WHERE embedding IS NOT NULL AND length(embedding) > 0 LIMIT 1",
            [],
            |row| row.get(0),
        ).optional()?;
        Ok(bytes.map(|b| b as usize / 8))
    }

    /// Retire the single-node, 4 KB "Local file" preview an older indexer wrote
    /// for `path`, once the file has been re-indexed as full-text chunks. The node
    /// is kept (reversible) but typed `doc_chunk_retired`, which every retrieval
    /// path already excludes, so the stale preview stops competing with the full
    /// document. Matches the exact `Path:` header line only.
    pub fn retire_legacy_file_preview(
        &self,
        path: &str,
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        let path_line = format!("\nPath: {path}\n");
        let changed = self.conn.execute(
            "UPDATE nodes SET node_type = 'doc_chunk_retired', layer = 'ephemeral', updated_at = ?1
             WHERE node_type = 'document' AND content LIKE 'Local file: %' AND instr(content, ?2) > 0",
            params![Utc::now().to_rfc3339(), path_line],
        )?;
        Ok(changed)
    }

    /// Read a node without touching `access_count` / `last_accessed` — for
    /// analysis passes that must not distort the graph's usage signal.
    pub fn peek_node(
        &self,
        id: &str,
    ) -> Result<Option<SpectrumNode>, Box<dyn std::error::Error + Send + Sync>> {
        self.get_node_without_access(id)
    }

    fn get_node_without_access(
        &self,
        id: &str,
    ) -> Result<Option<SpectrumNode>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, label, content, node_type,
                    COALESCE(layer, 'context'), COALESCE(access_count, 0),
                    COALESCE(last_accessed, updated_at), created_at, updated_at
             FROM nodes WHERE id = ?1",
        )?;

        let mut rows = stmt.query_map(params![id], |row| {
            Ok(SpectrumNode {
                id: row.get(0)?,
                label: row.get(1)?,
                content: row.get(2)?,
                node_type: row.get(3)?,
                layer: row.get(4)?,
                access_count: row.get(5)?,
                last_accessed: row.get(6)?,
                created_at: row.get(7)?,
                updated_at: row.get(8)?,
                connections: vec![],
            })
        })?;

        match rows.next() {
            Some(node) => Ok(Some(node?)),
            None => Ok(None),
        }
    }

    /// Apply temporal decay to all edges (maintenance task)
    pub fn decay_all_edges(&self) -> Result<u32, Box<dyn std::error::Error + Send + Sync>> {
        let edges = self.get_all_edges()?;
        let mut updated: u32 = 0;

        for edge in &edges {
            let decay = self.calculate_temporal_decay(&edge.last_reinforced);
            let new_weight = (edge.weight * decay).max(MIN_EDGE_WEIGHT);

            if (new_weight - edge.weight).abs() > 0.001 {
                self.conn.execute(
                    "UPDATE edges SET weight = ?1 WHERE id = ?2",
                    params![new_weight, edge.id],
                )?;
                updated += 1;
            }
        }

        Ok(updated)
    }

    /// Promote frequently-accessed ephemeral nodes to the context layer.
    /// Nodes that have been accessed 3+ times have proven their value —
    /// they graduate from ephemeral to permanent knowledge.
    pub fn promote_active_nodes(&self) -> Result<u32, Box<dyn std::error::Error + Send + Sync>> {
        let now = Utc::now().to_rfc3339();
        let promoted = self.conn.execute(
            "UPDATE nodes SET layer = 'context', updated_at = ?1
             WHERE layer = 'ephemeral' AND access_count >= 3
               AND node_type != 'suggestion'",
            params![now],
        )?;
        if promoted > 0 {
            eprintln!("[SpectrumGraph] Promoted {} ephemeral nodes to context layer", promoted);
        }
        Ok(promoted as u32)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  PERSIST / LOAD — Explicit Graph Serialization
    // ═══════════════════════════════════════════════════════════════════════

    /// Persist the current graph state to a JSON export file.
    /// This is a point-in-time snapshot that can be restored via `load()`.
    /// The SQLite database is always the source of truth; this provides
    /// portable backup / migration support.
    pub fn persist(&self, export_path: &Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let snapshot = self.get_full_graph()?;

        // Add metadata envelope
        let export = serde_json::json!({
            "format": "prismos-spectrum-graph-v1",
            "exported_at": Utc::now().to_rfc3339(),
            "snapshot": snapshot,
            "intent_log_count": self.conn.query_row(
                "SELECT COUNT(*) FROM intent_log", [], |row| row.get::<_, usize>(0)
            ).unwrap_or(0),
            "feedback_count": self.conn.query_row(
                "SELECT COUNT(*) FROM feedback", [], |row| row.get::<_, usize>(0)
            ).unwrap_or(0),
        });

        let json = serde_json::to_string_pretty(&export)?;
        std::fs::write(export_path, &json)?;

        Ok(format!("Persisted {} nodes, {} edges to {:?}",
            snapshot.nodes.len(), snapshot.edges.len(), export_path))
    }

    /// Load a previously persisted graph snapshot, merging into the current database.
    /// Compatible existing IDs retain local metadata; content/identity conflicts
    /// reject the complete import. New nodes and edges are inserted atomically.
    /// This supports the You-Port device handoff pattern.
    pub fn load(&self, import_path: &Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let json = std::fs::read_to_string(import_path)?;
        let export: serde_json::Value = serde_json::from_str(&json)?;

        let snapshot_val = export.get("snapshot")
            .ok_or("Invalid export: missing 'snapshot' field")?;
        let snapshot: GraphSnapshot = serde_json::from_value(snapshot_val.clone())?;

        let (nodes_imported, edges_imported) = self.import_snapshot(&snapshot)?;
        Ok(format!("Loaded {} new nodes, {} new edges from {:?}",
            nodes_imported, edges_imported, import_path))
    }

    /// Merge a complete snapshot without changing its node or relationship IDs.
    /// Existing IDs must match node label/content/type/layer or edge endpoints/
    /// relation. Compatible records retain their local timestamps, access counts,
    /// weights and reinforcement metadata. Any identity/content conflict rejects
    /// the complete import; all new nodes and edges commit together or roll back.
    pub fn import_snapshot(
        &self,
        snapshot: &GraphSnapshot,
    ) -> Result<(usize, usize), Box<dyn std::error::Error + Send + Sync>> {
        let mut node_ids = HashSet::new();
        for node in &snapshot.nodes {
            if node.id.trim().is_empty() || !node_ids.insert(node.id.as_str()) {
                return Err("Invalid graph snapshot: empty or duplicate node ID".into());
            }
        }
        let mut edge_ids = HashSet::new();
        for edge in &snapshot.edges {
            if edge.id.trim().is_empty() || !edge_ids.insert(edge.id.as_str()) {
                return Err("Invalid graph snapshot: empty or duplicate relationship ID".into());
            }
            if !node_ids.contains(edge.source_id.as_str())
                || !node_ids.contains(edge.target_id.as_str())
            {
                return Err("Invalid graph snapshot: relationship endpoint is missing".into());
            }
            if !edge.weight.is_finite() || !edge.momentum.is_finite() {
                return Err("Invalid graph snapshot: non-finite relationship weight".into());
            }
        }

        let tx = self.conn.unchecked_transaction()?;
        let mut nodes_imported = 0usize;
        let mut edges_imported = 0usize;

        // Keep local metadata only when the stored identity and content agree.
        for node in &snapshot.nodes {
            let compatible: Option<bool> = tx.query_row(
                "SELECT label = ?2 AND content = ?3 AND node_type = ?4 AND layer = ?5
                 FROM nodes WHERE id = ?1",
                params![node.id, node.label, node.content, node.node_type, node.layer],
                |row| row.get(0),
            ).optional()?;
            if compatible == Some(false) {
                return Err("Graph import conflict: an existing node ID has different content or identity. No changes were applied.".into());
            }
            if compatible.is_none() {
                tx.execute(
                    "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        node.id, node.label, node.content, node.node_type, node.layer,
                        node.access_count, node.last_accessed, node.created_at, node.updated_at
                    ],
                )?;
                nodes_imported += 1;
            }
        }

        // Matching relationship IDs must still refer to the same relationship.
        for edge in &snapshot.edges {
            let compatible: Option<bool> = tx.query_row(
                "SELECT source_id = ?2 AND target_id = ?3 AND relation = ?4
                 FROM edges WHERE id = ?1",
                params![edge.id, edge.source_id, edge.target_id, edge.relation],
                |row| row.get(0),
            ).optional()?;
            if compatible == Some(false) {
                return Err("Graph import conflict: an existing relationship ID has different endpoints or relation. No changes were applied.".into());
            }
            if compatible.is_none() {
                tx.execute(
                    "INSERT INTO edges (id, source_id, target_id, relation, weight, momentum, reinforcements, last_reinforced, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        edge.id, edge.source_id, edge.target_id, edge.relation, edge.weight,
                        edge.momentum, edge.reinforcements, edge.last_reinforced, edge.created_at
                    ],
                )?;
                edges_imported += 1;
            }
        }

        tx.commit()?;
        Ok((nodes_imported, edges_imported))
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  VECTOR SIMILARITY — NPU-Ready Embedding Support
    // ═══════════════════════════════════════════════════════════════════════

    /// Store a vector embedding for a node (stored as BLOB in SQLite).
    /// When a full embedding model (e.g., ONNX + sentence-transformers) is
    /// integrated, this enables semantic vector search alongside the
    /// relational graph layer.
    pub fn set_node_embedding(
        &self,
        node_id: &str,
        embedding: &[f64],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // Serialize f64 vector as little-endian bytes
        let bytes: Vec<u8> = embedding.iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();

        // Computing a search index does not refresh the underlying evidence.
        self.conn.execute(
            "UPDATE nodes SET embedding = ?1 WHERE id = ?2",
            params![bytes, node_id],
        )?;
        Ok(())
    }

    /// Retrieve a node's vector embedding
    pub fn get_node_embedding(
        &self,
        node_id: &str,
    ) -> Result<Option<Vec<f64>>, Box<dyn std::error::Error + Send + Sync>> {
        let result: Option<Vec<u8>> = self.conn.query_row(
            "SELECT embedding FROM nodes WHERE id = ?1",
            params![node_id],
            |row| row.get(0),
        ).ok();

        match result {
            Some(bytes) if !bytes.is_empty() => {
                let (chunks, _) = bytes.as_chunks::<8>();
                let floats: Vec<f64> = chunks
                    .iter()
                    .map(|chunk| f64::from_le_bytes(*chunk))
                    .collect();
                Ok(Some(floats))
            }
            _ => Ok(None),
        }
    }

    /// Cosine similarity search across all nodes with embeddings.
    /// Returns (node_id, similarity_score) pairs sorted by similarity.
    /// This is the vector layer of the multi-layered Spectrum Graph.
    pub fn vector_search(
        &self,
        query_embedding: &[f64],
        top_k: usize,
    ) -> Result<Vec<(String, f64)>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, embedding FROM nodes WHERE embedding IS NOT NULL
             AND node_type NOT IN ('suggestion', 'doc_chunk_retired')",
        )?;

        let mut results: Vec<(String, f64)> = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                Ok((id, bytes))
            })?
            .filter_map(|r| r.ok())
            .filter_map(|(id, bytes)| {
                if bytes.is_empty() { return None; }
                let (chunks, _) = bytes.as_chunks::<8>();
                let embedding: Vec<f64> = chunks
                    .iter()
                    .map(|chunk| f64::from_le_bytes(*chunk))
                    .collect();
                let sim = cosine_similarity(query_embedding, &embedding);
                Some((id, sim))
            })
            .collect();

        results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(top_k);
        Ok(results)
    }

    /// Nodes that don't have an embedding yet — newest first, so fresh
    /// knowledge becomes semantically searchable soonest. Used by the
    /// opportunistic per-query backfill in the refractive core (no migration
    /// needed: the graph embeds itself over time).
    pub fn nodes_missing_embedding(
        &self,
        limit: usize,
    ) -> Result<Vec<EmbeddingBackfillRow>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, label, content FROM nodes
             WHERE (embedding IS NULL OR length(embedding) = 0)
               AND node_type NOT IN ('suggestion', 'doc_chunk_retired')
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        let rows: Vec<(String, String, String)> = stmt
            .query_map(params![limit as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Identity anchor: core personal-layer nodes that should ALWAYS reach the
    /// prompt regardless of keyword/semantic match — this is how "who am I?" /
    /// "what are my rules?" get answered like a hosted assistant with a standing
    /// user profile. Populated by knowledge ingestion (user-* nodes) or any
    /// node saved with node_type='personal', layer='core'.
    pub fn pinned_profile_nodes(
        &self,
        limit: usize,
    ) -> Result<Vec<SpectrumNode>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, label, content, node_type,
                    COALESCE(layer, 'context'), COALESCE(access_count, 0),
                    COALESCE(last_accessed, updated_at), created_at, updated_at
             FROM nodes
             WHERE node_type = 'personal' AND COALESCE(layer, 'context') = 'core'
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        let nodes: Vec<SpectrumNode> = stmt
            .query_map(params![limit as i64], |row| {
                Ok(SpectrumNode {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    content: row.get(2)?,
                    node_type: row.get(3)?,
                    layer: row.get(4)?,
                    access_count: row.get(5)?,
                    last_accessed: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                    connections: vec![],
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(nodes)
    }

    /// Hybrid retrieval: keyword+graph results from `query_intent`, enriched
    /// with vector-similarity hits when a query embedding is available.
    /// Semantic-only hits (things keyword search can never find — "who am I?"
    /// shares no ≥4-char terms with the profile) are pulled in; nodes found by
    /// BOTH paths get an agreement boost. Falls back to plain `query_intent`
    /// when `query_embedding` is None, so retrieval quality can only go up.
    pub fn query_intent_hybrid(
        &self,
        raw_input: &str,
        intent_type: &str,
        entities: &[String],
        query_embedding: Option<&[f64]>,
    ) -> Result<Vec<IntentQueryResult>, Box<dyn std::error::Error + Send + Sync>> {
        self.query_intent_hybrid_logged(raw_input, raw_input, intent_type, entities, query_embedding)
    }

    /// [`query_intent_hybrid`] that searches with `raw_input` but records
    /// `log_input` in the intent log (see [`query_intent_logged`]).
    pub fn query_intent_hybrid_logged(
        &self,
        raw_input: &str,
        log_input: &str,
        intent_type: &str,
        entities: &[String],
        query_embedding: Option<&[f64]>,
    ) -> Result<Vec<IntentQueryResult>, Box<dyn std::error::Error + Send + Sync>> {
        let mut results = self.query_intent_logged(raw_input, log_input, intent_type, entities)?;
        let Some(qe) = query_embedding else {
            return Ok(results);
        };

        // Noise floor: below this cosine similarity a hit is topic drift, not
        // meaning. 0.35 is conservative for nomic-embed-text-class models.
        const SEMANTIC_FLOOR: f64 = 0.35;

        for (node_id, sim) in self.vector_search(qe, 12)? {
            if sim < SEMANTIC_FLOOR {
                continue;
            }
            if let Some(r) = results.iter_mut().find(|r| r.node.id == node_id) {
                // Keyword AND semantic agreement — strongest possible signal
                r.relevance_score += sim * 0.5;
            } else if let Ok(Some(node)) = self.get_node_without_access(&node_id) {
                let temporal_boost = self.calculate_temporal_boost(&node.updated_at);
                results.push(IntentQueryResult {
                    relevance_score: 0.3 + sim * 0.6,
                    path_strength: 0.0,
                    temporal_boost,
                    node,
                });
            }
        }

        results.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results.truncate(20);
        Ok(results)
    }

    /// Get total feedback signal count for analytics
    pub fn get_feedback_count(&self) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        let count: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM feedback", [], |row| row.get(0)
        )?;
        Ok(count)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  RESPONSE FEEDBACK — User-driven closed-loop learning
    // ═══════════════════════════════════════════════════════════════════════

    /// Store user feedback on a response (👍 = 1, 👎 = -1).
    /// Also adjusts edge weights for context nodes that were used:
    ///   - 👍 → reinforce edges between context nodes (good retrieval path)
    ///   - 👎 → weaken edges between context nodes (misleading retrieval path)
    pub fn submit_response_feedback(
        &self,
        conversation_id: &str,
        question: &str,
        response: &str,
        rating: i32,
        context_node_ids: &[String],
        model: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = Utc::now().to_rfc3339();
        let fb_id = Uuid::new_v4().to_string();
        let ctx_json = serde_json::to_string(context_node_ids).unwrap_or_default();

        // Store the feedback record
        self.conn.execute(
            "INSERT INTO response_feedback (id, conversation_id, question, response, rating, context_nodes, model, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![fb_id, conversation_id, question, response, rating, ctx_json, model, now],
        )?;

        // Adjust edge weights between context nodes based on feedback
        // 👍 (+1) → positive feedback signal (reinforce these paths)
        // 👎 (-1) → negative feedback signal (weaken these paths)
        let signal = rating as f64 * 0.3; // Scale: +0.3 or -0.3
        let context_count = context_node_ids.len().min(5);
        for i in 0..context_count {
            for j in (i + 1)..context_count {
                // Find existing edge between these nodes
                let edge = self.conn.query_row(
                    "SELECT id FROM edges WHERE (source_id = ?1 AND target_id = ?2) OR (source_id = ?2 AND target_id = ?1) LIMIT 1",
                    params![context_node_ids[i], context_node_ids[j]],
                    |row| row.get::<_, String>(0),
                );
                if let Ok(edge_id) = edge {
                    let _ = self.update_edge_weight(&edge_id, signal);
                }
            }
        }

        eprintln!(
            "[SpectrumGraph] Response feedback: {} (conv={}, {} context nodes, signal={})",
            if rating > 0 { "👍" } else { "👎" },
            &conversation_id[..8.min(conversation_id.len())],
            context_node_ids.len(),
            signal
        );

        Ok(())
    }

    /// Get highly-rated past Q&A pairs that are similar to a query.
    /// Used as few-shot examples to improve future responses.
    /// Returns up to `limit` entries as (question, response) tuples.
    pub fn get_good_examples(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>, Box<dyn std::error::Error + Send + Sync>> {
        // Extract significant words from query for LIKE matching
        let words: Vec<String> = query.split_whitespace()
            .filter(|w| w.len() >= 4)
            .take(3)
            .map(|w| w.to_lowercase())
            .collect();

        if words.is_empty() {
            return Ok(vec![]);
        }

        // Build a query that finds thumbs-up responses with overlapping words
        let mut results: Vec<(String, String)> = Vec::new();
        for word in &words {
            let pattern = format!("%{}%", word);
            let mut stmt = self.conn.prepare(
                "SELECT question, response FROM response_feedback
                 WHERE rating > 0 AND question LIKE ?1
                 ORDER BY created_at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![pattern, limit as u32], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for pair in rows.flatten() {
                // Avoid duplicates
                if !results.iter().any(|(q, _)| q == &pair.0) {
                    results.push(pair);
                }
            }
            if results.len() >= limit {
                break;
            }
        }

        results.truncate(limit);
        Ok(results)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  COGNITIVE IMPRINT — Adaptive Response Personality
    // ═══════════════════════════════════════════════════════════════════════

    /// Load the user's cognitive profile (creates default if none exists)
    pub fn get_cognitive_profile(
        &self,
    ) -> Result<crate::cognitive_profile::CognitiveProfile, Box<dyn std::error::Error + Send + Sync>> {
        let result = self.conn.query_row(
            "SELECT depth, creativity, formality, technical_level, example_preference, \
                    interaction_count, last_updated \
             FROM cognitive_profile WHERE id = 'default'",
            [],
            |row| {
                Ok(crate::cognitive_profile::CognitiveProfile {
                    depth: row.get(0)?,
                    creativity: row.get(1)?,
                    formality: row.get(2)?,
                    technical_level: row.get(3)?,
                    example_preference: row.get(4)?,
                    interaction_count: row.get(5)?,
                    last_updated: row.get(6)?,
                })
            },
        );

        match result {
            Ok(profile) => Ok(profile),
            Err(_) => {
                // No profile yet — create default
                let profile = crate::cognitive_profile::CognitiveProfile::default();
                self.save_cognitive_profile(&profile)?;
                Ok(profile)
            }
        }
    }

    /// Persist the cognitive profile to SQLite
    pub fn save_cognitive_profile(
        &self,
        profile: &crate::cognitive_profile::CognitiveProfile,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT OR REPLACE INTO cognitive_profile \
             (id, depth, creativity, formality, technical_level, example_preference, \
              interaction_count, last_updated) \
             VALUES ('default', ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                profile.depth,
                profile.creativity,
                profile.formality,
                profile.technical_level,
                profile.example_preference,
                profile.interaction_count,
                now,
            ],
        )?;
        // Also save a weekly snapshot for drift tracking
        let _ = self.save_cognitive_snapshot(profile);
        Ok(())
    }

    /// Get intent log entries for the last N days
    pub fn get_recent_intents(
        &self,
        days: u32,
    ) -> Result<Vec<RecentIntentRow>, Box<dyn std::error::Error + Send + Sync>> {
        let mut stmt = self.conn.prepare(
            "SELECT raw_input, intent_type, confidence, created_at
             FROM intent_log
             WHERE created_at > datetime('now', ?1)
             ORDER BY created_at DESC LIMIT 100",
        )?;

        let param = format!("-{} days", days);
        let rows = stmt
            .query_map(params![param], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, f64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(rows)
    }

    /// Lifetime stats for Brain Wrapped: (total_intents, distinct_active_days)
    pub fn get_lifetime_stats(&self) -> Result<(u32, u32), Box<dyn std::error::Error + Send + Sync>> {
        let total_intents: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM intent_log", [], |row| row.get(0))
            .unwrap_or(0);
        let days_active: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(DISTINCT DATE(created_at)) FROM intent_log",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        Ok((total_intents.max(0) as u32, days_active.max(0) as u32))
    }

    /// Generate a daily brief/recap from Spectrum Graph activity
    /// Returns stats about today's activity: intents processed, nodes created/updated,
    /// edges strengthened, top facets, and highlights
    pub fn get_daily_brief(&self) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
        // Intents processed today
        let intents_today: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM intent_log WHERE created_at > datetime('now', '-1 day')",
            [], |row| row.get(0)
        ).unwrap_or(0);

        // Nodes created today
        let nodes_created_today: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM nodes WHERE created_at > datetime('now', '-1 day')",
            [], |row| row.get(0)
        ).unwrap_or(0);

        // Nodes updated today (updated_at differs from created_at and is today)
        let nodes_updated_today: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM nodes WHERE updated_at > datetime('now', '-1 day') AND updated_at != created_at",
            [], |row| row.get(0)
        ).unwrap_or(0);

        // Edges strengthened today (reinforced recently)
        let edges_strengthened: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM edges WHERE last_reinforced > datetime('now', '-1 day') AND reinforcements > 0",
            [], |row| row.get(0)
        ).unwrap_or(0);

        // Total graph size
        let (total_nodes, total_edges) = self.stats().unwrap_or((0, 0));

        // Top facets (node types) created/accessed today
        let mut stmt = self.conn.prepare(
            "SELECT node_type, COUNT(*) as cnt FROM nodes
             WHERE created_at > datetime('now', '-1 day') OR last_accessed > datetime('now', '-1 day')
             GROUP BY node_type ORDER BY cnt DESC LIMIT 5"
        )?;
        let facets: Vec<(String, usize)> = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?))
        })?.filter_map(|r| r.ok()).collect();

        // Recent intent types today
        let mut stmt2 = self.conn.prepare(
            "SELECT intent_type, COUNT(*) as cnt FROM intent_log
             WHERE created_at > datetime('now', '-1 day')
             GROUP BY intent_type ORDER BY cnt DESC LIMIT 5"
        )?;
        let intent_types: Vec<(String, usize)> = stmt2.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?))
        })?.filter_map(|r| r.ok()).collect();

        // Strongest edge reinforced today
        let strongest_today: Option<(String, f64, i32)> = self.conn.query_row(
            "SELECT e.relation, e.weight, e.reinforcements FROM edges e
             WHERE e.last_reinforced > datetime('now', '-1 day')
             ORDER BY e.weight DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        ).ok();

        // Most accessed node today
        let busiest_node: Option<(String, String, i32)> = self.conn.query_row(
            "SELECT label, node_type, access_count FROM nodes
             WHERE last_accessed > datetime('now', '-1 day')
             ORDER BY access_count DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        ).ok();

        // ── Yesterday's activity (for Morning Brief context) ──
        let yesterday_intents: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM intent_log WHERE created_at BETWEEN datetime('now', '-2 days') AND datetime('now', '-1 day')",
            [], |row| row.get(0)
        ).unwrap_or(0);

        let yesterday_nodes: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM nodes WHERE created_at BETWEEN datetime('now', '-2 days') AND datetime('now', '-1 day')",
            [], |row| row.get(0)
        ).unwrap_or(0);

        // ── Pending topics: accessed recently but low engagement — good "continue" candidates ──
        let mut pending_stmt = self.conn.prepare(
            "SELECT label, node_type FROM nodes
             WHERE last_accessed > datetime('now', '-2 days')
               AND access_count <= 3
             ORDER BY last_accessed DESC LIMIT 4"
        )?;
        let pending_topics: Vec<serde_json::Value> = pending_stmt.query_map([], |row| {
            Ok(serde_json::json!({
                "label": row.get::<_, String>(0)?,
                "node_type": row.get::<_, String>(1)?,
            }))
        })?.filter_map(|r| r.ok()).collect();

        // ── Tomorrow priorities: highest-weight recently-active nodes ──
        let mut priority_stmt = self.conn.prepare(
            "SELECT n.label, n.node_type, SUM(e.weight) as total_weight FROM nodes n
             LEFT JOIN edges e ON n.id = e.source_id OR n.id = e.target_id
             WHERE n.last_accessed > datetime('now', '-3 days')
             GROUP BY n.id ORDER BY total_weight DESC LIMIT 4"
        )?;
        let tomorrow_priorities: Vec<serde_json::Value> = priority_stmt.query_map([], |row| {
            Ok(serde_json::json!({
                "label": row.get::<_, String>(0)?,
                "node_type": row.get::<_, String>(1)?,
                "weight": row.get::<_, f64>(2).unwrap_or(0.0),
            }))
        })?.filter_map(|r| r.ok()).collect();

        // ── New connections discovered today ──
        let new_connections_today: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM edges WHERE created_at > datetime('now', '-1 day')",
            [], |row| row.get(0)
        ).unwrap_or(0);

        // ── Graph growth streak: consecutive days with new nodes (max 30 lookback) ──
        let mut streak: usize = 0;
        for day_offset in 0..30 {
            let day_from = format!("-{} days", day_offset + 1);
            let day_to = format!("-{} days", day_offset);
            let count: usize = self.conn.query_row(
                &format!(
                    "SELECT COUNT(*) FROM nodes WHERE created_at BETWEEN datetime('now', '{}') AND datetime('now', '{}')",
                    day_from, day_to
                ),
                [], |row| row.get(0)
            ).unwrap_or(0);
            if count > 0 { streak += 1; } else { break; }
        }

        // Determine time of day for greeting context
        let hour = chrono::Local::now().hour();
        let time_period = if hour < 12 { "morning" } else if hour < 17 { "afternoon" } else { "evening" };
        let is_morning = hour < 12;
        let is_evening = hour >= 18;

        // Build highlights list
        let mut highlights: Vec<serde_json::Value> = Vec::new();
        if let Some((label, ntype, count)) = &busiest_node {
            highlights.push(serde_json::json!({
                "icon": "🎯",
                "text": format!("Most active: \"{}\" ({}) — accessed {} times", label, ntype, count)
            }));
        }
        if let Some((rel, weight, reinf)) = &strongest_today {
            highlights.push(serde_json::json!({
                "icon": "🔗",
                "text": format!("Strongest connection: \"{}\" — weight {:.2}, reinforced {}×", rel, weight, reinf)
            }));
        }
        if edges_strengthened > 0 {
            highlights.push(serde_json::json!({
                "icon": "💪",
                "text": format!("{} knowledge connections strengthened today", edges_strengthened)
            }));
        }
        if nodes_created_today > 0 {
            highlights.push(serde_json::json!({
                "icon": "✨",
                "text": format!("{} new knowledge nodes added to your graph", nodes_created_today)
            }));
        }

        let facet_map: serde_json::Value = facets.iter()
            .map(|(k, v)| (k.clone(), serde_json::json!(v)))
            .collect::<serde_json::Map<String, serde_json::Value>>()
            .into();

        let intent_type_map: serde_json::Value = intent_types.iter()
            .map(|(k, v)| (k.clone(), serde_json::json!(v)))
            .collect::<serde_json::Map<String, serde_json::Value>>()
            .into();

        Ok(serde_json::json!({
            "time_period": time_period,
            "is_morning": is_morning,
            "is_evening": is_evening,
            "intents_today": intents_today,
            "nodes_created": nodes_created_today,
            "nodes_updated": nodes_updated_today,
            "edges_strengthened": edges_strengthened,
            "total_nodes": total_nodes,
            "total_edges": total_edges,
            "top_facets": facet_map,
            "intent_types": intent_type_map,
            "highlights": highlights,
            "yesterday_intents": yesterday_intents,
            "yesterday_nodes": yesterday_nodes,
            "pending_topics": pending_topics,
            "tomorrow_priorities": tomorrow_priorities,
            "new_connections_today": new_connections_today,
            "growth_streak": streak,
        }))
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  COGNITIVE DRIFT — Weekly Snapshot & Drift Detection
    // ═══════════════════════════════════════════════════════════════════════

    /// Save a weekly cognitive profile snapshot for drift tracking
    pub fn save_cognitive_snapshot(
        &self,
        profile: &crate::cognitive_profile::CognitiveProfile,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = chrono::Utc::now();
        let iso_week = now.format("%G-W%V").to_string();
        let id = format!("snapshot-{}", iso_week);

        self.conn.execute(
            "INSERT OR REPLACE INTO cognitive_timeline \
             (id, iso_week, depth, creativity, formality, technical_level, \
              example_preference, interaction_count, snapshot_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                id,
                iso_week,
                profile.depth,
                profile.creativity,
                profile.formality,
                profile.technical_level,
                profile.example_preference,
                profile.interaction_count,
                now.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// Get cognitive drift: compare current profile against historical snapshots
    pub fn get_cognitive_drift(
        &self,
        weeks: u32,
    ) -> Result<crate::cognitive_profile::CognitiveDrift, Box<dyn std::error::Error + Send + Sync>>
    {
        let current = self.get_cognitive_profile()?;

        let mut stmt = self.conn.prepare(
            "SELECT iso_week, depth, creativity, formality, technical_level, \
                    example_preference, interaction_count, snapshot_at \
             FROM cognitive_timeline \
             ORDER BY snapshot_at DESC LIMIT ?1",
        )?;

        let snapshots: Vec<CognitiveSnapshotRow> = stmt
            .query_map(rusqlite::params![weeks], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })?
            .filter_map(|r| r.ok())
            .collect();

        let mut weekly_deltas = Vec::new();
        for (_week, depth, creativity, formality, tech, example, _count, _at) in &snapshots {
            weekly_deltas.push(crate::cognitive_profile::CognitiveDeltaSet {
                depth: current.depth - depth,
                creativity: current.creativity - creativity,
                formality: current.formality - formality,
                technical_level: current.technical_level - tech,
                example_preference: current.example_preference - example,
            });
        }

        let trend = if weekly_deltas.len() >= 2 {
            let recent = &weekly_deltas[0];
            let older = &weekly_deltas[weekly_deltas.len() - 1];
            let total_change = (recent.depth - older.depth).abs()
                + (recent.creativity - older.creativity).abs()
                + (recent.formality - older.formality).abs()
                + (recent.technical_level - older.technical_level).abs();
            if total_change > 0.3 {
                "evolving".to_string()
            } else if total_change > 0.1 {
                "shifting".to_string()
            } else {
                "stable".to_string()
            }
        } else {
            "insufficient_data".to_string()
        };

        // Build a previous profile from the latest snapshot for comparison
        let previous = if !snapshots.is_empty() {
            let (_, d, c, f, t, e, count, at) = &snapshots[0];
            Some(crate::cognitive_profile::CognitiveProfile {
                depth: *d,
                creativity: *c,
                formality: *f,
                technical_level: *t,
                example_preference: *e,
                interaction_count: *count as u32,
                last_updated: at.clone(),
            })
        } else {
            None
        };

        let summary = trend.clone();

        Ok(crate::cognitive_profile::CognitiveDrift {
            current,
            previous,
            deltas: if weekly_deltas.is_empty() {
                crate::cognitive_profile::CognitiveDeltaSet {
                    depth: 0.0,
                    creativity: 0.0,
                    formality: 0.0,
                    technical_level: 0.0,
                    example_preference: 0.0,
                }
            } else {
                weekly_deltas[0].clone()
            },
            summary,
            weeks_compared: snapshots.len() as u32,
        })
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  THOUGHT CURRENTS — Temporal Pattern Mining
    // ═══════════════════════════════════════════════════════════════════════

    /// Analyze thought currents from intent history
    pub fn get_thought_currents(
        &self,
    ) -> Result<Vec<crate::thought_currents::ThoughtCurrent>, Box<dyn std::error::Error + Send + Sync>>
    {
        let mut stmt = self.conn.prepare(
            "SELECT intent_type, raw_input, created_at FROM intent_log \
             WHERE created_at > datetime('now', '-90 days') \
             ORDER BY created_at DESC LIMIT 500",
        )?;

        let entries: Vec<(String, String, String)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1).unwrap_or_default(),
                    row.get::<_, String>(2)?,
                ))
            })?
            .filter_map(|r| r.ok())
            .collect();

        Ok(crate::thought_currents::analyze_thought_currents(&entries))
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  EDGE PROPHECY — Predictive Edge Suggestions
    // ═══════════════════════════════════════════════════════════════════════

    /// Predict potential edges between unconnected nodes
    pub fn predict_edges(
        &self,
        limit: usize,
    ) -> Result<Vec<crate::cognitive_profile::PredictedEdge>, Box<dyn std::error::Error + Send + Sync>>
    {
        let mut node_stmt = self.conn.prepare(
            "SELECT id, label, content, node_type FROM nodes \
             WHERE node_type != 'suggestion' \
             ORDER BY access_count DESC LIMIT 100",
        )?;

        let nodes: Vec<(String, String, String, String)> = node_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .filter_map(|r| r.ok())
            .collect();

        let existing_edges: std::collections::HashSet<(String, String)> = {
            let mut stmt = self.conn.prepare("SELECT source_id, target_id FROM edges")?;
            let results: Vec<(String, String)> = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .filter_map(|r| r.ok())
            .collect();
            results.into_iter().collect()
        };

        let dismissed: std::collections::HashSet<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT source_id, target_id FROM dismissed_predictions")?;
            let results: Vec<(String, String)> = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .filter_map(|r| r.ok())
            .collect();
            results.into_iter().collect()
        };

        let mut predictions: Vec<crate::cognitive_profile::PredictedEdge> = Vec::new();

        for i in 0..nodes.len() {
            for j in (i + 1)..nodes.len() {
                let (id_a, label_a, content_a, type_a) = &nodes[i];
                let (id_b, label_b, content_b, type_b) = &nodes[j];

                if existing_edges.contains(&(id_a.clone(), id_b.clone()))
                    || existing_edges.contains(&(id_b.clone(), id_a.clone()))
                    || dismissed.contains(&(id_a.clone(), id_b.clone()))
                    || dismissed.contains(&(id_b.clone(), id_a.clone()))
                {
                    continue;
                }

                let words_a: std::collections::HashSet<&str> = content_a
                    .split_whitespace()
                    .filter(|w| w.len() >= 4)
                    .collect();
                let words_b: std::collections::HashSet<&str> = content_b
                    .split_whitespace()
                    .filter(|w| w.len() >= 4)
                    .collect();

                let overlap = words_a.intersection(&words_b).count();
                let union_size = words_a.union(&words_b).count().max(1);
                let jaccard = overlap as f64 / union_size as f64;
                let type_bonus = if type_a == type_b { 0.15 } else { 0.0 };
                let confidence = (jaccard * 0.7 + type_bonus).min(1.0);

                if confidence >= 0.15 {
                    let reason = if overlap > 0 {
                        format!(
                            "{} shared keywords between \"{}\" and \"{}\"",
                            overlap, label_a, label_b
                        )
                    } else {
                        format!(
                            "Same domain ({}) — \"{}\" and \"{}\" may be related",
                            type_a, label_a, label_b
                        )
                    };

                    predictions.push(crate::cognitive_profile::PredictedEdge {
                        source_id: id_a.clone(),
                        target_id: id_b.clone(),
                        source_label: label_a.clone(),
                        target_label: label_b.clone(),
                        probability: confidence,
                        reason,
                        evidence_type: if overlap > 0 { "keyword_overlap".to_string() } else { "same_domain".to_string() },
                    });
                }
            }
        }

        predictions.sort_by(|a, b| {
            b.probability
                .partial_cmp(&a.probability)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        predictions.truncate(limit);
        Ok(predictions)
    }

    /// Confirm a predicted edge — actually create it in the graph
    pub fn confirm_predicted_edge(
        &self,
        source_id: &str,
        target_id: &str,
    ) -> Result<SpectrumEdge, Box<dyn std::error::Error + Send + Sync>> {
        self.add_edge(source_id, target_id, "predicted_confirmed", 0.7)
    }

    /// Dismiss a predicted edge — mark it so it won't be suggested again
    pub fn dismiss_predicted_edge(
        &self,
        source_id: &str,
        target_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT OR IGNORE INTO dismissed_predictions (id, source_id, target_id, dismissed_at) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![Uuid::new_v4().to_string(), source_id, target_id, now],
        )?;
        Ok(())
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  REFRACTION JOURNAL — Band Choice Logging
    // ═══════════════════════════════════════════════════════════════════════

    /// Log a refraction band decision
    pub fn log_refraction(
        &self,
        query: &str,
        query_type: &str,
        natural_band: &str,
        applied_band: &str,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let id = Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO refraction_log (id, query, query_type, natural_band, applied_band, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, query, query_type, natural_band, applied_band, now],
        )?;
        Ok(id)
    }

    /// Update a refraction log entry with the user's override choice
    pub fn update_refraction_choice(
        &self,
        log_id: &str,
        user_choice: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.conn.execute(
            "UPDATE refraction_log SET user_override = ?1 WHERE id = ?2",
            rusqlite::params![user_choice, log_id],
        )?;
        Ok(())
    }

    /// Get refraction insights — aggregated band usage statistics
    pub fn get_refraction_insights(
        &self,
    ) -> Result<crate::cognitive_profile::RefractionInsights, Box<dyn std::error::Error + Send + Sync>>
    {
        let mut band_stmt = self.conn.prepare(
            "SELECT applied_band, COUNT(*) FROM refraction_log \
             GROUP BY applied_band ORDER BY COUNT(*) DESC",
        )?;
        let band_counts: std::collections::HashMap<String, u32> = band_stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
            })?
            .filter_map(|r| r.ok())
            .collect();

        let override_count: u32 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM refraction_log WHERE user_override IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        let total_count: u32 = self
            .conn
            .query_row("SELECT COUNT(*) FROM refraction_log", [], |row| row.get(0))
            .unwrap_or(0);

        let most_common_shift: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT natural_band, applied_band FROM refraction_log \
                 WHERE natural_band != applied_band \
                 GROUP BY natural_band, applied_band \
                 ORDER BY COUNT(*) DESC LIMIT 1",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .ok();

        let override_rate = if total_count > 0 {
            override_count as f64 / total_count as f64
        } else {
            0.0
        };

        Ok(crate::cognitive_profile::RefractionInsights {
            total_refractions: total_count,
            band_distribution: band_counts.iter().map(|(k, v)| (k.clone(), *v as f64)).collect(),
            band_by_query_type: std::collections::HashMap::new(),
            blind_spots: Vec::new(),
            growth_score: override_rate,
            insights: {
                let mut ins = Vec::new();
                if let Some((from, to)) = &most_common_shift {
                    ins.push(format!("Most common shift: {} → {}", from, to));
                }
                if override_rate > 0.3 {
                    ins.push(format!("High override rate ({:.0}%) — you often refine band choices", override_rate * 100.0));
                }
                ins
            },
        })
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  AGENT MEMORY — Per-Agent Key-Value Store
    // ═══════════════════════════════════════════════════════════════════════

    /// Store a memory entry for an agent
    pub fn store_agent_memory(
        &self,
        agent_name: &str,
        key: &str,
        value: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = chrono::Utc::now().to_rfc3339();
        let id = format!("{}-{}", agent_name, key);

        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(value.as_bytes());
        let hash = format!("{:x}", hasher.finalize());

        self.conn.execute(
            "INSERT OR REPLACE INTO agent_memory \
             (id, agent_name, memory_key, memory_value, content_hash, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, \
              COALESCE((SELECT created_at FROM agent_memory WHERE id = ?1), ?6), ?6)",
            rusqlite::params![id, agent_name, key, value, hash, now],
        )?;
        Ok(())
    }

    /// Recall memory entries for an agent
    pub fn recall_agent_memory(
        &self,
        agent_name: &str,
        limit: usize,
    ) -> Result<Vec<crate::cognitive_profile::AgentMemoryEntry>, Box<dyn std::error::Error + Send + Sync>>
    {
        let mut stmt = self.conn.prepare(
            "SELECT agent_name, memory_key, memory_value, created_at, updated_at \
             FROM agent_memory WHERE agent_name = ?1 \
             ORDER BY updated_at DESC LIMIT ?2",
        )?;

        let entries = stmt
            .query_map(rusqlite::params![agent_name, limit as u32], |row| {
                let agent: String = row.get(0)?;
                let key: String = row.get(1)?;
                let value: String = row.get(2)?;
                let created: String = row.get(3)?;
                Ok(crate::cognitive_profile::AgentMemoryEntry {
                    id: format!("{}-{}", agent, key),
                    agent_name: agent,
                    query_summary: key,
                    decision: value,
                    band_used: String::new(),
                    feedback_rating: None,
                    created_at: created,
                })
            })?
            .filter_map(|r| r.ok())
            .collect();

        Ok(entries)
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  DOMAIN PROFILE — Persistence Layer
    // ═══════════════════════════════════════════════════════════════════════

    /// Get the stored domain profile
    pub fn get_domain_profile(
        &self,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
        let result = self.conn.query_row(
            "SELECT domain_counts, total_queries, primary_domain, confidence, last_updated \
             FROM domain_profile WHERE id = 'default'",
            [],
            |row| {
                Ok(serde_json::json!({
                    "domain_counts": serde_json::from_str::<serde_json::Value>(
                        &row.get::<_, String>(0)?
                    ).unwrap_or(serde_json::json!({})),
                    "total_queries": row.get::<_, i64>(1)?,
                    "primary_domain": row.get::<_, String>(2)?,
                    "confidence": row.get::<_, f64>(3)?,
                    "last_updated": row.get::<_, String>(4)?,
                }))
            },
        );

        match result {
            Ok(profile) => Ok(profile),
            Err(_) => Ok(serde_json::json!({
                "domain_counts": {},
                "total_queries": 0,
                "primary_domain": "General",
                "confidence": 0.0,
                "last_updated": "",
            })),
        }
    }

    /// Save the domain profile to SQLite
    pub fn save_domain_profile(
        &self,
        domain_counts: &str,
        total_queries: i64,
        primary_domain: &str,
        confidence: f64,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT OR REPLACE INTO domain_profile \
             (id, domain_counts, total_queries, primary_domain, confidence, last_updated) \
             VALUES ('default', ?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![domain_counts, total_queries, primary_domain, confidence, now],
        )?;
        Ok(())
    }

    // ═══════════════════════════════════════════════════════════════════════
    //  MODEL PERFORMANCE — Per-Model Tracking
    // ═══════════════════════════════════════════════════════════════════════

    /// Store a model performance data point
    pub fn store_model_performance(
        &self,
        model_name: &str,
        domain: &str,
        latency_ms: f64,
        satisfaction: f64,
        query_type: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let id = Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO model_performance \
             (id, model_name, domain, latency_ms, satisfaction, query_type, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![id, model_name, domain, latency_ms, satisfaction, query_type, now],
        )?;
        Ok(())
    }

    /// Get model recommendations based on historical performance
    pub fn get_model_recommendations(
        &self,
    ) -> Result<Vec<crate::model_tracker::ModelRecommendation>, Box<dyn std::error::Error + Send + Sync>>
    {
        let mut stmt = self.conn.prepare(
            "SELECT model_name, domain, latency_ms, satisfaction \
             FROM model_performance \
             WHERE created_at > datetime('now', '-30 days') \
             ORDER BY created_at DESC LIMIT 500",
        )?;

        let records: Vec<crate::model_tracker::ModelPerformance> = stmt
            .query_map([], |row| {
                Ok(crate::model_tracker::ModelPerformance {
                    model: row.get(0)?,
                    domain: row.get(1)?,
                    query_type: String::new(),
                    latency_ms: row.get::<_, f64>(2)? as u64,
                    tokens_generated: None,
                    user_feedback: {
                        let sat: f64 = row.get(3)?;
                        if sat > 0.5 { Some(true) } else if sat < -0.5 { Some(false) } else { None }
                    },
                    timestamp: String::new(),
                })
            })?
            .filter_map(|r| r.ok())
            .collect();

        Ok(crate::model_tracker::generate_recommendations(&records))
    }
}

// ─── Utility: Cosine Similarity ────────────────────────────────────────────────

/// Compute cosine similarity between two vectors
fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    let len = a.len().min(b.len());
    if len == 0 {
        return 0.0;
    }
    let dot: f64 = a[..len].iter().zip(b[..len].iter()).map(|(x, y)| x * y).sum();
    let mag_a: f64 = a[..len].iter().map(|x| x * x).sum::<f64>().sqrt();
    let mag_b: f64 = b[..len].iter().map(|x| x * x).sum::<f64>().sqrt();
    if mag_a > 0.0 && mag_b > 0.0 {
        (dot / (mag_a * mag_b)).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  GRAPH MERGE/DIFF ENGINE — Multi-Device Sync
// ═══════════════════════════════════════════════════════════════════════════════
//
//  Supports three merge strategies:
//    1. "theirs" — incoming overwrites local on conflict
//    2. "ours"   — local wins on conflict
//    3. "latest" — whichever was updated more recently wins
//
//  A "conflict" occurs when a node with the same ID exists on both sides
//  but has different content/label/type. Edges are merged additively;
//  if both sides have the same edge, the higher weight wins.

/// Resolution strategy for merge conflicts
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MergeStrategy {
    Theirs,  // Incoming snapshot wins on conflict
    Ours,    // Local graph wins on conflict
    Latest,  // Most recently updated version wins
}

impl MergeStrategy {
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "theirs" => MergeStrategy::Theirs,
            "ours" => MergeStrategy::Ours,
            _ => MergeStrategy::Latest,
        }
    }
}

/// A single conflict detected during merge diff
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeConflict {
    pub entity_type: String,        // "node" or "edge"
    pub entity_id: String,
    pub field: String,              // which field differs
    pub local_value: String,
    pub remote_value: String,
    pub resolution: String,         // "kept_local" | "took_remote" | "took_latest"
    pub resolved_value: String,
}

/// Full diff report between local graph and incoming snapshot
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeDiff {
    pub nodes_only_local: usize,
    pub nodes_only_remote: usize,
    pub nodes_both: usize,
    pub nodes_conflicted: usize,
    pub edges_only_local: usize,
    pub edges_only_remote: usize,
    pub edges_both: usize,
    pub edges_conflicted: usize,
    pub conflicts: Vec<MergeConflict>,
}

/// Result of a completed merge operation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeResult {
    pub success: bool,
    pub strategy: String,
    pub nodes_added: usize,
    pub nodes_updated: usize,
    pub nodes_skipped: usize,
    pub edges_added: usize,
    pub edges_updated: usize,
    pub edges_skipped: usize,
    pub conflicts_resolved: usize,
    pub diff: MergeDiff,
    pub message: String,
}

impl SpectrumGraph {
    /// Compute a diff between the local graph and an incoming snapshot
    /// without modifying any data. Returns a MergeDiff with all conflicts.
    pub fn diff_graph(
        &self,
        incoming: &GraphSnapshot,
        strategy: &MergeStrategy,
    ) -> Result<MergeDiff, Box<dyn std::error::Error + Send + Sync>> {
        let mut diff = MergeDiff {
            nodes_only_local: 0,
            nodes_only_remote: 0,
            nodes_both: 0,
            nodes_conflicted: 0,
            edges_only_local: 0,
            edges_only_remote: 0,
            edges_both: 0,
            edges_conflicted: 0,
            conflicts: Vec::new(),
        };

        // Build incoming lookup maps
        let incoming_nodes: HashMap<String, &SpectrumNode> =
            incoming.nodes.iter().map(|n| (n.id.clone(), n)).collect();
        let incoming_edges: HashMap<String, &SpectrumEdge> =
            incoming.edges.iter().map(|e| (e.id.clone(), e)).collect();

        // Get local data
        let local_nodes = self.get_all_nodes()?;
        let local_edges = self.get_all_edges()?;
        let local_node_map: HashMap<String, &SpectrumNode> =
            local_nodes.iter().map(|n| (n.id.clone(), n)).collect();
        let local_edge_map: HashMap<String, &SpectrumEdge> =
            local_edges.iter().map(|e| (e.id.clone(), e)).collect();

        // --- Node diff ---
        // Nodes only in local
        for id in local_node_map.keys() {
            if !incoming_nodes.contains_key(id) {
                diff.nodes_only_local += 1;
            }
        }

        // Nodes in incoming
        for (id, remote_node) in &incoming_nodes {
            match local_node_map.get(id) {
                None => {
                    diff.nodes_only_remote += 1;
                }
                Some(local_node) => {
                    diff.nodes_both += 1;

                    // Check for content conflicts
                    if local_node.content != remote_node.content
                        || local_node.label != remote_node.label
                    {
                        diff.nodes_conflicted += 1;

                        let resolution = match strategy {
                            MergeStrategy::Theirs => "took_remote".to_string(),
                            MergeStrategy::Ours => "kept_local".to_string(),
                            MergeStrategy::Latest => {
                                if remote_node.updated_at > local_node.updated_at {
                                    "took_remote".to_string()
                                } else {
                                    "kept_local".to_string()
                                }
                            }
                        };

                        let resolved_value = match resolution.as_str() {
                            "took_remote" => remote_node.label.clone(),
                            _ => local_node.label.clone(),
                        };

                        if local_node.label != remote_node.label {
                            diff.conflicts.push(MergeConflict {
                                entity_type: "node".into(),
                                entity_id: id.clone(),
                                field: "label".into(),
                                local_value: local_node.label.clone(),
                                remote_value: remote_node.label.clone(),
                                resolution: resolution.clone(),
                                resolved_value: resolved_value.clone(),
                            });
                        }
                        if local_node.content != remote_node.content {
                            let resolved_content = match resolution.as_str() {
                                "took_remote" => remote_node.content.clone(),
                                _ => local_node.content.clone(),
                            };
                            diff.conflicts.push(MergeConflict {
                                entity_type: "node".into(),
                                entity_id: id.clone(),
                                field: "content".into(),
                                local_value: if local_node.content.chars().count() > 80 {
                                    format!("{}…", local_node.content.chars().take(80).collect::<String>())
                                } else {
                                    local_node.content.clone()
                                },
                                remote_value: if remote_node.content.chars().count() > 80 {
                                    format!("{}…", remote_node.content.chars().take(80).collect::<String>())
                                } else {
                                    remote_node.content.clone()
                                },
                                resolution: resolution.clone(),
                                resolved_value: if resolved_content.chars().count() > 80 {
                                    format!("{}…", resolved_content.chars().take(80).collect::<String>())
                                } else {
                                    resolved_content
                                },
                            });
                        }
                    }
                }
            }
        }

        // --- Edge diff ---
        for id in local_edge_map.keys() {
            if !incoming_edges.contains_key(id) {
                diff.edges_only_local += 1;
            }
        }

        for (id, remote_edge) in &incoming_edges {
            match local_edge_map.get(id) {
                None => {
                    diff.edges_only_remote += 1;
                }
                Some(local_edge) => {
                    diff.edges_both += 1;

                    if (local_edge.weight - remote_edge.weight).abs() > 0.01
                        || local_edge.reinforcements != remote_edge.reinforcements
                    {
                        diff.edges_conflicted += 1;

                        let resolution = match strategy {
                            MergeStrategy::Theirs => "took_remote".to_string(),
                            MergeStrategy::Ours => "kept_local".to_string(),
                            MergeStrategy::Latest => {
                                if remote_edge.last_reinforced > local_edge.last_reinforced {
                                    "took_remote".to_string()
                                } else {
                                    "kept_local".to_string()
                                }
                            }
                        };

                        diff.conflicts.push(MergeConflict {
                            entity_type: "edge".into(),
                            entity_id: id.clone(),
                            field: "weight".into(),
                            local_value: format!("{:.3} (×{})", local_edge.weight, local_edge.reinforcements),
                            remote_value: format!("{:.3} (×{})", remote_edge.weight, remote_edge.reinforcements),
                            resolution: resolution.clone(),
                            resolved_value: match resolution.as_str() {
                                "took_remote" => format!("{:.3}", remote_edge.weight),
                                _ => format!("{:.3}", local_edge.weight),
                            },
                        });
                    }
                }
            }
        }

        Ok(diff)
    }

    /// Merge an incoming graph snapshot into the local database.
    /// Applies the specified strategy for conflict resolution.
    pub fn merge_graph(
        &self,
        incoming: &GraphSnapshot,
        strategy: &MergeStrategy,
    ) -> Result<MergeResult, Box<dyn std::error::Error + Send + Sync>> {
        let diff = self.diff_graph(incoming, strategy)?;
        let now = Utc::now().to_rfc3339();

        let mut nodes_added = 0_usize;
        let mut nodes_updated = 0_usize;
        let mut nodes_skipped = 0_usize;
        let mut edges_added = 0_usize;
        let mut edges_updated = 0_usize;
        let mut edges_skipped = 0_usize;

        // --- Merge nodes ---
        for remote_node in &incoming.nodes {
            let exists: bool = self.conn.query_row(
                "SELECT COUNT(*) > 0 FROM nodes WHERE id = ?1",
                params![remote_node.id],
                |row| row.get(0),
            )?;

            if !exists {
                // New node — insert directly
                self.conn.execute(
                    "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        remote_node.id, remote_node.label, remote_node.content,
                        remote_node.node_type, remote_node.layer, remote_node.access_count,
                        remote_node.last_accessed, remote_node.created_at, remote_node.updated_at
                    ],
                )?;
                nodes_added += 1;
            } else {
                // Existing node — check for conflict
                let local_label: String = self.conn.query_row(
                    "SELECT label FROM nodes WHERE id = ?1",
                    params![remote_node.id],
                    |row| row.get(0),
                )?;
                let local_content: String = self.conn.query_row(
                    "SELECT content FROM nodes WHERE id = ?1",
                    params![remote_node.id],
                    |row| row.get(0),
                )?;
                let local_updated: String = self.conn.query_row(
                    "SELECT updated_at FROM nodes WHERE id = ?1",
                    params![remote_node.id],
                    |row| row.get(0),
                )?;

                if local_label == remote_node.label && local_content == remote_node.content {
                    // No conflict — merge access_count (take max)
                    let local_access: u32 = self.conn.query_row(
                        "SELECT COALESCE(access_count, 0) FROM nodes WHERE id = ?1",
                        params![remote_node.id],
                        |row| row.get(0),
                    )?;
                    if remote_node.access_count > local_access {
                        self.conn.execute(
                            "UPDATE nodes SET access_count = ?1 WHERE id = ?2",
                            params![remote_node.access_count, remote_node.id],
                        )?;
                    }
                    nodes_skipped += 1;
                } else {
                    // Conflict — apply strategy
                    let should_update = match strategy {
                        MergeStrategy::Theirs => true,
                        MergeStrategy::Ours => false,
                        MergeStrategy::Latest => remote_node.updated_at > local_updated,
                    };

                    if should_update {
                        self.conn.execute(
                            "UPDATE nodes SET label = ?1, content = ?2, node_type = ?3, layer = ?4, updated_at = ?5
                             WHERE id = ?6",
                            params![
                                remote_node.label, remote_node.content, remote_node.node_type,
                                remote_node.layer, &now, remote_node.id
                            ],
                        )?;
                        nodes_updated += 1;
                    } else {
                        nodes_skipped += 1;
                    }
                }
            }
        }

        // --- Merge edges ---
        for remote_edge in &incoming.edges {
            let exists: bool = self.conn.query_row(
                "SELECT COUNT(*) > 0 FROM edges WHERE id = ?1",
                params![remote_edge.id],
                |row| row.get(0),
            )?;

            if !exists {
                // Check that both endpoints exist before inserting
                let src_exists: bool = self.conn.query_row(
                    "SELECT COUNT(*) > 0 FROM nodes WHERE id = ?1",
                    params![remote_edge.source_id],
                    |row| row.get(0),
                )?;
                let tgt_exists: bool = self.conn.query_row(
                    "SELECT COUNT(*) > 0 FROM nodes WHERE id = ?1",
                    params![remote_edge.target_id],
                    |row| row.get(0),
                )?;

                if src_exists && tgt_exists {
                    self.conn.execute(
                        "INSERT INTO edges (id, source_id, target_id, relation, weight, momentum, reinforcements, last_reinforced, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            remote_edge.id, remote_edge.source_id, remote_edge.target_id,
                            remote_edge.relation, remote_edge.weight, remote_edge.momentum,
                            remote_edge.reinforcements, remote_edge.last_reinforced, remote_edge.created_at
                        ],
                    )?;
                    edges_added += 1;
                } else {
                    edges_skipped += 1;
                }
            } else {
                // Existing edge — compare weights
                let local_weight: f64 = self.conn.query_row(
                    "SELECT weight FROM edges WHERE id = ?1",
                    params![remote_edge.id],
                    |row| row.get(0),
                )?;
                let local_reinforced: String = self.conn.query_row(
                    "SELECT COALESCE(last_reinforced, created_at) FROM edges WHERE id = ?1",
                    params![remote_edge.id],
                    |row| row.get(0),
                )?;

                if (local_weight - remote_edge.weight).abs() <= 0.01 {
                    edges_skipped += 1;
                } else {
                    let should_update = match strategy {
                        MergeStrategy::Theirs => true,
                        MergeStrategy::Ours => false,
                        MergeStrategy::Latest => remote_edge.last_reinforced > local_reinforced,
                    };

                    if should_update {
                        self.conn.execute(
                            "UPDATE edges SET weight = ?1, momentum = ?2, reinforcements = ?3, last_reinforced = ?4
                             WHERE id = ?5",
                            params![
                                remote_edge.weight, remote_edge.momentum,
                                remote_edge.reinforcements, remote_edge.last_reinforced,
                                remote_edge.id
                            ],
                        )?;
                        edges_updated += 1;
                    } else {
                        edges_skipped += 1;
                    }
                }
            }
        }

        let conflicts_resolved = diff.conflicts.len();
        let strategy_str = match strategy {
            MergeStrategy::Theirs => "theirs",
            MergeStrategy::Ours => "ours",
            MergeStrategy::Latest => "latest",
        };

        let message = format!(
            "Merge complete (strategy: {}): +{} nodes, ~{} updated, +{} edges, ~{} updated, {} conflicts resolved",
            strategy_str, nodes_added, nodes_updated, edges_added, edges_updated, conflicts_resolved
        );

        Ok(MergeResult {
            success: true,
            strategy: strategy_str.to_string(),
            nodes_added,
            nodes_updated,
            nodes_skipped,
            edges_added,
            edges_updated,
            edges_skipped,
            conflicts_resolved,
            diff,
            message,
        })
    }

    /// Export the current graph as a portable sync package (unencrypted JSON).
    /// Used for cross-device sync where You-Port encryption wraps the transport.
    pub fn export_sync_package(&self) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let snapshot = self.get_full_graph()?;
        let package = serde_json::json!({
            "format": "prismos-sync-v1",
            "device_id": Uuid::new_v4().to_string(),
            "exported_at": Utc::now().to_rfc3339(),
            "snapshot": snapshot,
        });
        serde_json::to_string_pretty(&package).map_err(|e| e.into())
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  TESTS — Spectrum Graph Engine
// ═══════════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: &[f64]) -> Vec<f64> {
        let n = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        v.iter().map(|x| x / n).collect()
    }

    #[test]
    fn hybrid_library_search_fuses_keyword_and_semantic_and_respects_the_floor() {
        let dir = tempfile::tempdir().unwrap();
        let g = SpectrumGraph::new(dir.path()).unwrap();
        let chunks = |source: &str, text: &str| {
            g.index_document_source(source, &[SourceDocumentChunk { content: text.into(), char_start: 0, char_end: text.chars().count() }]).unwrap()[0].clone()
        };
        // Many chunks share the keyword "patch"; the right one says it in other words.
        let noise: Vec<String> = (0..12).map(|i| chunks(&format!("handoff-{i}.md"), &format!("patch {i} applied to the patch queue patch notes"))).collect();
        let target = chunks("sap-basis-security.md", "SAP publishes security notes on the second Tuesday of every month.");
        let off_topic = chunks("bread.md", "Sourdough needs a long cold proof.");
        for id in &noise { g.set_node_embedding(id, &unit(&[1.0, 0.0, 0.0])).unwrap(); }
        g.set_node_embedding(&target, &unit(&[0.0, 1.0, 0.05])).unwrap();
        g.set_node_embedding(&off_topic, &unit(&[0.0, 0.2, 1.0])).unwrap();
        let question = unit(&[0.05, 1.0, 0.0]);

        let keyword_only = g.query_doc_chunks_hybrid("when is SAP patch day", 4, None).unwrap();
        assert!(keyword_only.iter().all(|h| h.node.id != target), "keyword ranking alone is drowned by the noise");
        let fused = g.query_doc_chunks_hybrid("when is SAP patch day", 4, Some(&question)).unwrap();
        assert_eq!(fused.len(), 4);
        assert!(fused.iter().any(|h| h.node.id == target), "the semantic neighbour must be fused in");
        assert!(fused.iter().all(|h| h.node.id != off_topic), "below the floor stays out");
        // Nothing matches either way → nothing returned (no junk from vectors alone).
        let nothing = g.query_doc_chunks_hybrid("football", 4, Some(&unit(&[0.0, 0.0, -1.0]))).unwrap();
        assert!(nothing.is_empty());
        // Vectors of another dimension never compare.
        assert!(g.vector_search_doc_chunks(&[1.0, 0.0], 5).unwrap().is_empty());
    }

    /// Create a SpectrumGraph backed by a temp directory (auto-cleaned)
    fn test_graph() -> (SpectrumGraph, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let graph = SpectrumGraph::new(dir.path()).expect("failed to create graph");
        (graph, dir)
    }

    // ─── Construction & Schema ─────────────────────────────────────────────

    #[test]
    fn test_new_creates_empty_graph() {
        let (g, _dir) = test_graph();
        let (nodes, edges) = g.stats().unwrap();
        assert_eq!(nodes, 0);
        assert_eq!(edges, 0);
    }

    #[test]
    fn test_seed_demo_data_populates_graph() {
        let (g, _dir) = test_graph();
        assert!(g.seed_demo_data().unwrap()); // returns true on first call
        let (nodes, edges) = g.stats().unwrap();
        assert!(nodes >= 10, "expected ≥10 demo nodes, got {}", nodes);
        assert!(edges >= 8, "expected ≥8 demo edges, got {}", edges);
        // Second call should skip (graph already has data)
        assert!(!g.seed_demo_data().unwrap());
    }

    // ─── Node CRUD ─────────────────────────────────────────────────────────

    #[test]
    fn test_add_and_get_node() {
        let (g, _dir) = test_graph();
        let node = g.add_node("Test Label", "Some content", "work").unwrap();
        assert_eq!(node.label, "Test Label");
        assert_eq!(node.node_type, "work");
        assert_eq!(node.layer, "context"); // default layer

        let fetched = g.get_node(&node.id).unwrap().unwrap();
        assert_eq!(fetched.label, "Test Label");
        assert_eq!(fetched.access_count, 1); // get_node increments
    }

    #[test]
    fn test_add_node_with_layer() {
        let (g, _dir) = test_graph();
        let node = g.add_node_with_layer("Core Node", "core stuff", "learning", "core").unwrap();
        assert_eq!(node.layer, "core");
    }

    #[test]
    fn test_add_node_deduplicates_only_identical_fragments() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("Budget", "v1 content", "finance").unwrap();
        let n2 = g.add_node("Budget", "v1 content", "finance").unwrap();
        assert_eq!(n1.id, n2.id);
        assert_eq!(n2.access_count, 1);
        let different_content = g.add_node("Budget", "v2 content", "finance").unwrap();
        let different_layer = g.add_node_with_layer("Budget", "v1 content", "finance", "core").unwrap();
        assert_ne!(n1.id, different_content.id);
        assert_ne!(n1.id, different_layer.id);
        let (count, _) = g.stats().unwrap();
        assert_eq!(count, 3, "distinct content and layers must retain their identities");
    }

    #[test]
    fn test_document_source_reindex_preserves_identity_freshness_and_embedding() {
        let (graph, _dir) = test_graph();
        let chunks = vec![SourceDocumentChunk { content: "A sourced fact".into(), char_start: 0, char_end: 14 }];
        let ids = graph.index_document_source("/fixtures/one/notes.md", &chunks).unwrap();
        graph.conn.execute("UPDATE nodes SET updated_at='2020-01-01T00:00:00Z' WHERE id=?1", params![ids[0]]).unwrap();
        graph.set_node_embedding(&ids[0], &[1.0, 0.0]).unwrap();
        let before = graph.get_node_without_access(&ids[0]).unwrap().unwrap();
        assert_eq!(before.updated_at, "2020-01-01T00:00:00Z");
        assert_eq!(ids, graph.index_document_source("/fixtures/one/notes.md", &chunks).unwrap());
        let after = graph.get_node_without_access(&ids[0]).unwrap().unwrap();
        assert_eq!(before.updated_at, after.updated_at);
        assert_eq!(before.access_count, after.access_count);
        assert_eq!(graph.get_node_embedding(&ids[0]).unwrap(), Some(vec![1.0, 0.0]));
        let distinct = graph.index_document_source("/fixtures/two/notes.md", &chunks).unwrap();
        assert_ne!(ids, distinct);
        let changed = vec![SourceDocumentChunk { content: "A revised fact".into(), char_start: 0, char_end: 14 }];
        assert_eq!(ids, graph.index_document_source("/fixtures/one/notes.md", &changed).unwrap());
        assert!(graph.get_node_embedding(&ids[0]).unwrap().is_none());
        assert!(graph.get_node_without_access(&ids[0]).unwrap().unwrap().content.contains("A revised fact"));
    }

    #[test]
    fn test_document_source_retires_obsolete_chunks_preserving_user_links() {
        let (graph, _dir) = test_graph();
        let chunks = vec![
            SourceDocumentChunk { content: "first source".into(), char_start: 0, char_end: 12 },
            SourceDocumentChunk { content: "stalerare evidence".into(), char_start: 12, char_end: 30 },
        ];
        let ids = graph.index_document_source("source.md", &chunks).unwrap();
        let user = graph.add_node("My note", "user content", "note").unwrap();
        let custom = graph.add_edge(&user.id, &ids[1], "user_reference", 1.0).unwrap();
        graph.set_node_embedding(&ids[1], &[1.0, 0.0]).unwrap();
        graph.index_document_source("source.md", &chunks[..1]).unwrap();
        let retired = graph.get_node_without_access(&ids[1]).unwrap().unwrap();
        assert_eq!(retired.node_type, "doc_chunk_retired");
        assert_eq!(graph.get_node_without_access(&user.id).unwrap().unwrap().content, "user content");
        assert!(graph.get_connections(&ids[1]).unwrap().iter().any(|edge| edge.id == custom.id));
        assert!(graph.query_intent("stalerare", "query", &[]).unwrap().iter().all(|r| r.node.id != ids[1]));
        assert!(graph.vector_search(&[1.0, 0.0], 20).unwrap().iter().all(|(id, _)| id != &ids[1]));
        assert!(graph.nodes_missing_embedding(100).unwrap().iter().all(|(id, _, _)| id != &ids[1]));
        let restored = graph.index_document_source("source.md", &chunks).unwrap();
        assert_eq!(restored, ids);
        assert_eq!(graph.get_node_without_access(&ids[1]).unwrap().unwrap().node_type, "doc_chunk");
        assert!(graph.get_connections(&ids[1]).unwrap().iter().any(|edge| edge.relation == "has_chunk"));
    }

    #[test]
    fn test_document_source_rejects_invalid_spans_without_partial_writes() {
        let (graph, _dir) = test_graph();
        let before = graph.get_full_graph().unwrap();
        let invalid = vec![SourceDocumentChunk { content: "界".into(), char_start: 0, char_end: 3 }];
        assert!(graph.index_document_source("invalid.md", &invalid).is_err());
        let after = graph.get_full_graph().unwrap();
        assert_eq!(before.nodes.len(), after.nodes.len());
        assert_eq!(before.edges.len(), after.edges.len());
    }

    #[test]
    fn test_add_document_preserves_same_filename_from_distinct_sources() {
        let (g, _dir) = test_graph();
        let a = g.add_node("README.md", "Path: /projects/alpha/README.md\nShared text", "document").unwrap();
        let b = g.add_node("README.md", "Path: /projects/beta/README.md\nShared text", "document").unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(g.deduplicate_nodes().unwrap(), 0);
        assert_eq!(g.stats().unwrap().0, 2);
    }

    #[test]
    fn test_search_nodes() {
        let (g, _dir) = test_graph();
        g.add_node("Rust Async Patterns", "async/await ownership", "learning").unwrap();
        g.add_node("Cooking Recipes", "pasta pizza bread", "note").unwrap();

        let results = g.search_nodes("Rust").unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].label, "Rust Async Patterns");
    }

    #[test]
    fn test_delete_node() {
        let (g, _dir) = test_graph();
        let node = g.add_node("Temp", "delete me", "note").unwrap();
        g.delete_node(&node.id).unwrap();
        assert!(g.get_node(&node.id).unwrap().is_none());
    }

    #[test]
    fn test_update_node() {
        let (g, _dir) = test_graph();
        let node = g.add_node("Old Title", "old content", "note").unwrap();
        g.update_node(&node.id, "New Title", "new content").unwrap();
        let updated = g.get_node(&node.id).unwrap().unwrap();
        assert_eq!(updated.label, "New Title");
        assert_eq!(updated.content, "new content");
    }

    #[test]
    fn test_get_all_nodes_populates_connections() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "content a", "work").unwrap();
        let n2 = g.add_node("B", "content b", "work").unwrap();
        g.add_edge(&n1.id, &n2.id, "related", 1.0).unwrap();

        let nodes = g.get_all_nodes().unwrap();
        // At least one node should have connections populated
        let connected = nodes.iter().any(|n| !n.connections.is_empty());
        assert!(connected, "connections not populated in get_all_nodes");
    }

    fn memory_fixture() -> (SpectrumGraph, tempfile::TempDir, Vec<String>) {
        let (g, dir) = test_graph();
        let chunks = vec![
            SourceDocumentChunk { content: "first passage".into(), char_start: 0, char_end: 13 },
            SourceDocumentChunk { content: "second passage".into(), char_start: 13, char_end: 27 },
            SourceDocumentChunk { content: "third passage".into(), char_start: 27, char_end: 40 },
        ];
        let ids = g.index_document_source("fixture.md", &chunks).unwrap();
        // Re-index with two chunks: the third becomes doc_chunk_retired.
        g.index_document_source("fixture.md", &chunks[..2]).unwrap();
        (g, dir, ids)
    }

    #[test]
    fn test_get_memory_nodes_excludes_exactly_passages_and_suggestions() {
        let (g, _dir, chunk_ids) = memory_fixture();
        let kept_types = ["learning", "entity", "work", "conversation", "reference", "note"];
        let mut kept_ids = Vec::new();
        for t in kept_types {
            kept_ids.push(g.add_node(&format!("A {t}"), &format!("long {t} body ").repeat(50), t).unwrap().id);
        }
        let suggestion = g.add_node("Card", "generated card", "suggestion").unwrap();
        let doc_id = document_node_id("fixture.md");
        assert_eq!(g.get_node_without_access(&chunk_ids[2]).unwrap().unwrap().node_type, "doc_chunk_retired");

        let all = g.get_all_nodes().unwrap();
        let memory = g.get_memory_nodes().unwrap();
        let memory_ids: HashSet<&str> = memory.iter().map(|n| n.id.as_str()).collect();

        // Exactly the three types are gone; every other node is kept.
        let expected: Vec<&SpectrumNode> = all.iter()
            .filter(|n| !matches!(n.node_type.as_str(), "suggestion" | "doc_chunk" | "doc_chunk_retired"))
            .collect();
        assert_eq!(memory.len(), expected.len());
        assert_eq!(memory.len(), kept_types.len() + 1, "six kept types plus the document node");
        assert!(memory_ids.contains(doc_id.as_str()));
        for id in &kept_ids { assert!(memory_ids.contains(id.as_str())); }
        assert!(!memory_ids.contains(suggestion.id.as_str()));
        for id in &chunk_ids { assert!(!memory_ids.contains(id.as_str())); }

        // Same order as the full list, full content, same fields.
        let expected_order: Vec<&str> = expected.iter().map(|n| n.id.as_str()).collect();
        let actual_order: Vec<&str> = memory.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(actual_order, expected_order);
        for (m, e) in memory.iter().zip(expected.iter()) {
            assert_eq!(m.content, e.content);
            assert_eq!(m.label, e.label);
            assert_eq!(m.access_count, e.access_count);
        }
    }

    #[test]
    fn test_get_memory_nodes_connections_only_point_inside_the_list() {
        let (g, _dir, chunk_ids) = memory_fixture();
        let a = g.add_node("A", "a", "learning").unwrap();
        let b = g.add_node("B", "b", "entity").unwrap();
        let card = g.add_node("Card", "c", "suggestion").unwrap();
        let doc_id = document_node_id("fixture.md");
        g.add_edge(&a.id, &b.id, "related", 1.0).unwrap();
        g.add_edge(&a.id, &card.id, "related", 1.0).unwrap();
        g.add_edge(&a.id, &chunk_ids[0], "cites", 1.0).unwrap();
        g.add_edge(&doc_id, &a.id, "mentions", 1.0).unwrap();

        let memory = g.get_memory_nodes().unwrap();
        let ids: HashSet<&str> = memory.iter().map(|n| n.id.as_str()).collect();
        for n in &memory {
            for c in &n.connections { assert!(ids.contains(c.as_str()), "dangling connection {c}"); }
        }
        let find = |id: &str| memory.iter().find(|n| n.id == id).unwrap();
        let mut want_a = vec![b.id.clone(), doc_id.clone()];
        want_a.sort();
        assert_eq!(find(&a.id).connections, want_a);
        assert_eq!(find(&b.id).connections, vec![a.id.clone()]);
        // The document's has_chunk edges point at passages, which are not listed.
        assert_eq!(find(&doc_id).connections, vec![a.id.clone()]);
        // The edges themselves are untouched and still reachable per node.
        assert_eq!(g.get_connections(&doc_id).unwrap().iter().filter(|e| e.relation == "has_chunk").count(), 2);

        // get_all_nodes is unchanged: it still reports every edge end.
        let all = g.get_all_nodes().unwrap();
        let full_a = all.iter().find(|n| n.id == a.id).unwrap();
        assert_eq!(full_a.connections.len(), 4);
        assert_eq!(all.len(), memory.len() + chunk_ids.len() + 1);
    }

    #[test]
    fn test_get_memory_nodes_json_is_at_least_10x_smaller_on_a_passage_heavy_graph() {
        let (g, _dir) = test_graph();
        for i in 0..50 {
            g.add_node(&format!("Note {i}"), &format!("An ordinary note number {i} with a short body."), "note").unwrap();
        }
        let passage: String = "lorem ipsum dolor sit amet ".repeat(80).chars().take(2000).collect();
        let chunks: Vec<SourceDocumentChunk> = (0..300).map(|i| SourceDocumentChunk {
            content: passage.clone(), char_start: i * 2000, char_end: (i + 1) * 2000,
        }).collect();
        g.index_document_source("synthetic.md", &chunks).unwrap();
        for i in 0..1000 {
            g.add_node(&format!("Card {i}"), &format!("Generated suggestion card number {i} with some explanatory text"), "suggestion").unwrap();
        }
        let full = serde_json::to_string(&g.get_all_nodes().unwrap()).unwrap();
        let memory = serde_json::to_string(&g.get_memory_nodes().unwrap()).unwrap();
        assert!(full.len() >= 10 * memory.len(), "full {} bytes vs memory {} bytes", full.len(), memory.len());
        assert_eq!(g.get_memory_nodes().unwrap().len(), 51);
    }

    /// Measurement on a COPY of a real graph. Prints counts, sizes and timings
    /// only, never node text. Run with PRISMOS_BENCH_APP_DIR set and --ignored.
    #[test]
    #[ignore]
    fn bench_memory_nodes_vs_all_nodes_on_a_graph_copy() {
        let dir = std::env::var("PRISMOS_BENCH_APP_DIR").expect("set PRISMOS_BENCH_APP_DIR to a directory holding a COPY of spectrum_graph.db");
        let g = SpectrumGraph::new(Path::new(&dir)).unwrap();
        let measure = |name: &str, read: &dyn Fn() -> Vec<SpectrumNode>| {
            let mut times = Vec::new();
            let mut count = 0;
            let mut bytes = 0;
            for _ in 0..5 {
                let start = std::time::Instant::now();
                let nodes = read();
                let json = serde_json::to_string(&nodes).unwrap();
                times.push(start.elapsed().as_secs_f64() * 1000.0);
                count = nodes.len();
                bytes = json.len();
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!("{name:<16} nodes={count:>6}  json_bytes={bytes:>10}  median_ms(read+serialize, 5 runs)={:.1}", times[2]);
            bytes
        };
        let full = measure("get_all_nodes", &|| g.get_all_nodes().unwrap());
        let memory = measure("get_memory_nodes", &|| g.get_memory_nodes().unwrap());
        println!("size ratio: {:.1}x smaller", full as f64 / memory.max(1) as f64);
    }

    // ─── Edge Operations ───────────────────────────────────────────────────

    #[test]
    fn test_add_edge() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "work").unwrap();
        let n2 = g.add_node("B", "b", "work").unwrap();
        let edge = g.add_edge(&n1.id, &n2.id, "supports", 0.8).unwrap();
        assert_eq!(edge.relation, "supports");
        assert!((edge.weight - 0.8).abs() < 1e-9);
    }

    #[test]
    fn test_edge_weight_clamped() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "work").unwrap();
        let n2 = g.add_node("B", "b", "work").unwrap();
        let edge = g.add_edge(&n1.id, &n2.id, "test", 999.0).unwrap();
        assert!(edge.weight <= MAX_EDGE_WEIGHT, "weight should be clamped to MAX_EDGE_WEIGHT");
    }

    #[test]
    fn test_get_or_create_edge_creates_new() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("X", "x", "note").unwrap();
        let n2 = g.add_node("Y", "y", "note").unwrap();
        let (edge, created) = g.get_or_create_edge(&n1.id, &n2.id, "linked").unwrap();
        assert!(created);
        assert_eq!(edge.relation, "linked");
    }

    #[test]
    fn test_get_or_create_edge_returns_existing() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("X", "x", "note").unwrap();
        let n2 = g.add_node("Y", "y", "note").unwrap();
        let (e1, created1) = g.get_or_create_edge(&n1.id, &n2.id, "linked").unwrap();
        let (e2, created2) = g.get_or_create_edge(&n1.id, &n2.id, "linked").unwrap();
        assert!(created1);
        assert!(!created2, "second call should return existing edge");
        assert_eq!(e1.id, e2.id);
    }

    #[test]
    fn test_directed_edge_identity_preserves_relation_direction_and_feedback_target() {
        let (g, _dir) = test_graph();
        let a = g.add_node("First", "first fact", "note").unwrap();
        let b = g.add_node("Second", "second fact", "note").unwrap();
        let (mentions, _) = g.get_or_create_edge(&a.id, &b.id, "mentions").unwrap();
        let (derived, created) = g.get_or_create_edge(&a.id, &b.id, "derived_from").unwrap();
        assert!(created, "another relation between the same endpoints must be distinct");
        let (reverse, created) = g.get_or_create_edge(&b.id, &a.id, "mentions").unwrap();
        assert!(created, "the reverse direction must retain its own identity");
        assert_ne!(mentions.id, derived.id);
        assert_ne!(mentions.id, reverse.id);
        let (repeated, created) = g.get_or_create_edge(&a.id, &b.id, "mentions").unwrap();
        assert!(!created);
        assert_eq!(repeated.id, mentions.id);
        let reinforced = g.update_edge_weight(&repeated.id, 1.0).unwrap();
        assert!(reinforced.weight > mentions.weight);
        let edges = g.get_all_edges().unwrap();
        assert_eq!(edges.len(), 3);
        assert_eq!(edges.iter().find(|edge| edge.id == derived.id).unwrap().reinforcements, 0);
        assert_eq!(edges.iter().find(|edge| edge.id == reverse.id).unwrap().reinforcements, 0);
        assert_eq!(edges.iter().find(|edge| edge.id == mentions.id).unwrap().reinforcements, 1);
    }

    #[test]
    fn test_explicit_undirected_edge_reuses_reverse_but_preserves_other_relations() {
        let (g, _dir) = test_graph();
        let a = g.add_node("First", "first fact", "note").unwrap();
        let b = g.add_node("Second", "second fact", "note").unwrap();
        let existing = g.add_edge(&b.id, &a.id, "co_referenced", 2.0).unwrap();
        let (reused, created) = g.get_or_create_undirected_edge(&a.id, &b.id, "co_referenced").unwrap();
        assert!(!created, "symmetric callers must reuse a previously stored reverse edge");
        assert_eq!(reused.id, existing.id);
        let (different_relation, created) = g.get_or_create_undirected_edge(&a.id, &b.id, "co_occurs").unwrap();
        assert!(created);
        assert_ne!(different_relation.id, existing.id);
        assert_eq!(g.stats().unwrap().1, 2);
    }

    #[test]
    fn test_update_edge_weight_reinforces() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "work").unwrap();
        let n2 = g.add_node("B", "b", "work").unwrap();
        let edge = g.add_edge(&n1.id, &n2.id, "test", 1.0).unwrap();
        let updated = g.update_edge_weight(&edge.id, 1.0).unwrap();
        assert!(updated.weight > edge.weight, "positive signal should increase weight");
        assert_eq!(updated.reinforcements, 1);
        assert!(updated.momentum > 0.0, "momentum should be positive after positive signal");
    }

    #[test]
    fn test_get_connections() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("Hub", "hub node", "work").unwrap();
        let n2 = g.add_node("Spoke1", "spoke", "work").unwrap();
        let n3 = g.add_node("Spoke2", "spoke", "work").unwrap();
        g.add_edge(&n1.id, &n2.id, "connects", 1.0).unwrap();
        g.add_edge(&n1.id, &n3.id, "connects", 0.5).unwrap();

        let conns = g.get_connections(&n1.id).unwrap();
        assert_eq!(conns.len(), 2);
    }

    #[test]
    fn test_get_all_edges() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "work").unwrap();
        let n2 = g.add_node("B", "b", "work").unwrap();
        g.add_edge(&n1.id, &n2.id, "e1", 1.0).unwrap();
        let edges = g.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
    }

    // ─── Query Intent ──────────────────────────────────────────────────────

    #[test]
    fn test_query_intent_ignores_punctuation_around_terms() {
        let (g, _dir) = test_graph();
        g.add_node("Visual Composer", "SAP Note 3594142 fixes CVE-2025-31324 in the metadata uploader.", "doc_chunk").unwrap();
        g.add_node("Cooking Pasta", "Italian pasta recipe with fresh tomatoes", "note").unwrap();
        // Every other word is a stop word or too short: only the CVE id can match.
        let results = g.query_intent("Tell me about CVE-2025-31324?", "Query", &[]).unwrap();
        assert!(results.iter().any(|r| r.node.content.contains("3594142")));
        let quoted = g.query_intent("what about \"(rsau/enable)\"", "Query", &[]).unwrap();
        assert!(quoted.is_empty(), "no node mentions rsau/enable");
    }

    #[test]
    fn test_query_intent_finds_late_nodes_and_prefers_rare_terms() {
        let (g, _dir) = test_graph();
        // Many earlier nodes share the common words; the answer is added last.
        for i in 0..60 {
            g.add_node(&format!("Patch note {i}"), "security patch notes for 2026 and the release calendar", "doc_chunk").unwrap();
        }
        g.add_node("Approuter", "Keep @sap/approuter at 23.0.0 or later after the 2026 security patch", "doc_chunk").unwrap();
        let results = g.query_intent("Which @sap/approuter version after the 2026 security patch?", "Query", &[]).unwrap();
        assert_eq!(results[0].node.label, "Approuter", "a rare term outweighs common ones");
        // The 62nd node matches both words; reading only 30 rows per word missed that.
        g.add_node("Patch Day", "SAP security notes ship on the second tuesday", "doc_chunk").unwrap();
        let late = g.query_intent("security tuesday", "Query", &[]).unwrap();
        assert_eq!(late[0].node.label, "Patch Day", "a late node matching every term ranks first");
    }

    #[test]
    fn test_query_intent_does_not_let_chunk_neighbours_outvote_a_precise_match() {
        let (g, _dir) = test_graph();
        let spans = |texts: Vec<String>| {
            let mut at = 0;
            texts.into_iter().map(|content| {
                let n = content.chars().count();
                let chunk = SourceDocumentChunk { content, char_start: at, char_end: at + n };
                at += n;
                chunk
            }).collect::<Vec<_>>()
        };
        let long = spans((0..6).map(|i| format!("security release planning notes, part {i}")).collect());
        g.index_document_source("long-guide.md", &long).unwrap();
        let precise = spans(vec!["security: keep approuter at 23.0.0".to_string()]);
        g.index_document_source("advisory.md", &precise).unwrap();
        let results = g.query_intent("security approuter", "Query", &[]).unwrap();
        let first_chunk = results.iter().find(|r| r.node.node_type == "doc_chunk").unwrap();
        assert!(first_chunk.node.label.contains("advisory.md"), "got {}", first_chunk.node.label);
    }

    fn chunk_spans(texts: Vec<String>) -> Vec<SourceDocumentChunk> {
        let mut at = 0;
        texts
            .into_iter()
            .map(|content| {
                let n = content.chars().count();
                let chunk = SourceDocumentChunk { content, char_start: at, char_end: at + n };
                at += n;
                chunk
            })
            .collect()
    }

    /// A personal graph: hundreds of newer, densely linked notes that share
    /// the common words of a question, and one older passage with the answer.
    fn crowded_graph() -> (SpectrumGraph, tempfile::TempDir) {
        let (g, dir) = test_graph();
        let mut texts: Vec<String> = (0..4).map(|i| format!("Basis checklist part {i}: review the logs and the security notes")).collect();
        texts.insert(2, "SAP Note 3594142 fixes CVE-2025-31324 in the Visual Composer metadata uploader.".to_string());
        g.index_document_source("sap-threats.md", &chunk_spans(texts)).unwrap();
        let mut ids = Vec::new();
        for i in 0..240 {
            let node = g
                .add_node(&format!("SAP learning {i}"), "SAP note fixes: check the logs, security patches and system notes", "learning")
                .unwrap();
            ids.push(node.id);
        }
        for i in 0..ids.len() {
            for j in 1..=4 {
                g.add_edge(&ids[i], &ids[(i + j * 7) % ids.len()], "related_to", 1.0).unwrap();
            }
        }
        (g, dir)
    }

    #[test]
    fn test_query_doc_chunks_finds_the_passage_in_a_crowded_graph() {
        let (g, _dir) = crowded_graph();
        let passages = g.query_doc_chunks("Which SAP Note fixes CVE-2025-31324?", 8).unwrap();
        assert!(passages.iter().all(|p| p.node.node_type == "doc_chunk"));
        assert!(passages[0].node.content.contains("3594142"), "got {}", passages[0].node.label);
        assert!(g.query_doc_chunks("hello there", 8).unwrap().is_empty(), "no term, no passages");
    }

    #[test]
    fn test_query_intent_puts_a_rare_term_passage_first_in_a_crowded_graph() {
        let (g, _dir) = crowded_graph();
        let results = g.query_intent("Which SAP Note fixes CVE-2025-31324?", "Query", &[]).unwrap();
        assert!(results.len() <= 20);
        assert!(results[0].node.content.contains("3594142"), "got {}", results[0].node.label);
        // Only common words: no passage is pinned, the linked notes still lead.
        let common = g.query_intent("security notes logs", "Query", &[]).unwrap();
        assert_eq!(common[0].node.node_type, "learning");
    }

    #[test]
    fn test_query_intent_bounds_long_pasted_queries() {
        let (g, _dir) = test_graph();
        g.add_node("Gateway", "gw/reg_no_conn_info should have bits one to four set", "doc_chunk").unwrap();
        let mut query: Vec<String> = (0..80).map(|i| format!("word{i:02}")).collect();
        query.push("gw/reg_no_conn_info".into());
        let results = g.query_intent(&query.join(" "), "Query", &[]).unwrap();
        assert_eq!(results.first().map(|r| r.node.label.as_str()), Some("Gateway"), "the longest, most specific term survives the cap");
    }

    #[test]
    fn test_query_intent_matches_nodes() {
        let (g, _dir) = test_graph();
        g.add_node("Rust Ownership", "Understanding Rust borrow checker and lifetimes", "learning").unwrap();
        g.add_node("Cooking Pasta", "Italian pasta recipe with fresh tomatoes", "note").unwrap();

        let results = g.query_intent("Rust lifetimes borrow", "Query", &[]).unwrap();
        assert!(!results.is_empty(), "should match at least one node");
        assert_eq!(results[0].node.label, "Rust Ownership");
    }

    // ─── Graph Operations ──────────────────────────────────────────────────

    #[test]
    fn test_clear_graph() {
        let (g, _dir) = test_graph();
        g.add_node("A", "a", "work").unwrap();
        g.add_node("B", "b", "work").unwrap();
        let (nodes, edges) = g.clear_graph().unwrap();
        assert_eq!(nodes, 2);
        assert_eq!(edges, 0);
        let (remaining, _) = g.stats().unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn test_get_full_graph() {
        let (g, _dir) = test_graph();
        g.add_node("A", "a", "work").unwrap();
        let snapshot = g.get_full_graph().unwrap();
        assert_eq!(snapshot.nodes.len(), 1);
        assert_eq!(snapshot.stats.node_count, 1);
    }

    #[test]
    fn test_get_metrics_on_empty_graph() {
        let (g, _dir) = test_graph();
        let metrics = g.get_metrics().unwrap();
        assert_eq!(metrics.node_count, 0);
        assert_eq!(metrics.edge_count, 0);
        assert!((metrics.avg_edge_weight - 0.0).abs() < 1e-9);
    }

    #[test]
    fn test_get_metrics_with_data() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("Work", "daily tasks", "work").unwrap();
        let n2 = g.add_node("Health", "exercise log", "health").unwrap();
        g.add_edge(&n1.id, &n2.id, "enables", 2.0).unwrap();

        let metrics = g.get_metrics().unwrap();
        assert_eq!(metrics.node_count, 2);
        assert_eq!(metrics.edge_count, 1);
        assert!((metrics.avg_edge_weight - 2.0).abs() < 1e-9);
        assert_eq!(metrics.facet_distribution.len(), 2);
    }

    // ─── Deduplication ─────────────────────────────────────────────────────

    #[test]
    fn test_deduplicate_nodes() {
        let (g, _dir) = test_graph();
        // Insert duplicates by bypassing the dedup in add_node
        let now = Utc::now().to_rfc3339();
        for i in 0..3 {
            g.conn.execute(
                "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
                 VALUES (?1, 'Same', 'content', 'note', 'context', ?2, ?3, ?3, ?3)",
                params![format!("dup-{}", i), i as u32, now],
            ).unwrap();
        }
        let (before, _) = g.stats().unwrap();
        assert_eq!(before, 3);

        let merged = g.deduplicate_nodes().unwrap();
        assert_eq!(merged, 2, "should have merged 2 duplicates");

        let (after, _) = g.stats().unwrap();
        assert_eq!(after, 1);
    }

    #[test]
    fn test_dedup_preserves_distinct_content_and_layers() {
        let (g, _dir) = test_graph();
        let now = Utc::now().to_rfc3339();
        for (id, content, layer) in [
            ("original", "first fact", "context"),
            ("duplicate", "first fact", "context"),
            ("other-content", "second fact", "context"),
            ("other-layer", "first fact", "core"),
        ] {
            g.conn.execute(
                "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
                 VALUES (?1, 'Shared title', ?2, 'note', ?3, 0, ?4, ?4, ?4)",
                params![id, content, layer, now],
            ).unwrap();
        }
        assert_eq!(g.deduplicate_nodes().unwrap(), 1);
        assert_eq!(g.stats().unwrap().0, 3);
        assert_eq!(g.get_node_without_access("other-content").unwrap().unwrap().content, "second fact");
        assert_eq!(g.get_node_without_access("other-layer").unwrap().unwrap().layer, "core");
    }

    #[test]
    fn test_dedup_redirects_relationships_without_removing_unrelated_self_edges() {
        let (g, _dir) = test_graph();
        let keeper = g.add_node("Same", "same fact", "note").unwrap();
        let neighbor = g.add_node("Neighbor", "other fact", "note").unwrap();
        g.conn.execute(
            "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
             SELECT 'duplicate', label, content, node_type, layer, 2, last_accessed, '2100-01-01', updated_at
             FROM nodes WHERE id = ?1",
            params![keeper.id],
        ).unwrap();
        let moved = g.add_edge("duplicate", &neighbor.id, "supports", 2.5).unwrap();
        let unrelated = g.add_edge(&neighbor.id, &neighbor.id, "reflects", 1.0).unwrap();
        let existing = g.add_edge(&keeper.id, &keeper.id, "reflects", 1.0).unwrap();
        let collapsed = g.add_edge("duplicate", &keeper.id, "same_as", 1.0).unwrap();
        assert_eq!(g.deduplicate_nodes().unwrap(), 1);
        let edges = g.get_all_edges().unwrap();
        assert_eq!(edges.len(), 3);
        let redirected = edges.iter().find(|e| e.id == moved.id).unwrap();
        assert_eq!(redirected.source_id, keeper.id);
        assert_eq!(redirected.target_id, neighbor.id);
        assert_eq!(redirected.weight, 2.5);
        assert!(edges.iter().any(|e| e.id == unrelated.id));
        assert!(edges.iter().any(|e| e.id == existing.id));
        assert!(!edges.iter().any(|e| e.id == collapsed.id));
    }

    #[test]
    fn test_dedup_failure_rolls_back_preceding_node_and_edge_changes() {
        let (g, _dir) = test_graph();
        let now = Utc::now().to_rfc3339();
        for i in 0..3 {
            g.conn.execute(
                "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
                 VALUES (?1, 'Same', 'same fact', 'note', 'context', 1, ?2, ?2, ?2)",
                params![format!("duplicate-{i}"), now],
            ).unwrap();
        }
        g.add_edge("duplicate-1", "duplicate-2", "same_as", 1.0).unwrap();
        let before = serde_json::to_value(g.get_full_graph().unwrap()).unwrap();
        g.conn.execute_batch(
            "CREATE TRIGGER reject_second_delete BEFORE DELETE ON nodes
             WHEN OLD.id = 'duplicate-2'
             BEGIN SELECT RAISE(ABORT, 'injected delete failure'); END;",
        ).unwrap();
        assert!(g.deduplicate_nodes().is_err());
        let after = serde_json::to_value(g.get_full_graph().unwrap()).unwrap();
        assert_eq!(before, after, "failed dedup must roll back the entire operation");
    }

    // ─── Temporal Helpers ──────────────────────────────────────────────────

    #[test]
    fn test_temporal_decay_recent_edge() {
        let (g, _dir) = test_graph();
        let now = Utc::now().to_rfc3339();
        let decay = g.calculate_temporal_decay(&now);
        // Should be very close to 1.0 for a just-reinforced edge
        assert!(decay > 0.99, "decay for recent edge should be ~1.0, got {}", decay);
    }

    #[test]
    fn test_temporal_decay_empty_timestamp() {
        let (g, _dir) = test_graph();
        let decay = g.calculate_temporal_decay("");
        assert!((decay - 0.9).abs() < 1e-9, "empty timestamp should return 0.9 default");
    }

    #[test]
    fn test_temporal_boost_recent_node() {
        let (g, _dir) = test_graph();
        let now = Utc::now().to_rfc3339();
        let boost = g.calculate_temporal_boost(&now);
        assert!(boost > 0.9, "boost for recently updated node should be high, got {}", boost);
    }

    // ─── Vector Embeddings ─────────────────────────────────────────────────

    #[test]
    fn test_set_and_get_embedding() {
        let (g, _dir) = test_graph();
        let node = g.add_node("Embed Test", "content", "note").unwrap();
        let embedding = vec![0.1, 0.2, 0.3, 0.4, 0.5];
        g.set_node_embedding(&node.id, &embedding).unwrap();

        let loaded = g.get_node_embedding(&node.id).unwrap().unwrap();
        assert_eq!(loaded.len(), 5);
        assert!((loaded[0] - 0.1).abs() < 1e-9);
        assert!((loaded[4] - 0.5).abs() < 1e-9);
    }

    #[test]
    fn test_vector_search() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "note").unwrap();
        let n2 = g.add_node("B", "b", "note").unwrap();
        g.set_node_embedding(&n1.id, &[1.0, 0.0, 0.0]).unwrap();
        g.set_node_embedding(&n2.id, &[0.0, 1.0, 0.0]).unwrap();

        let results = g.vector_search(&[1.0, 0.0, 0.0], 5).unwrap();
        assert!(!results.is_empty());
        // n1 should be the best match (identical vector)
        assert_eq!(results[0].0, n1.id);
        assert!((results[0].1 - 1.0).abs() < 1e-9);
    }

    // ─── Response Feedback ─────────────────────────────────────────────────

    #[test]
    fn test_submit_and_count_feedback() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "work").unwrap();
        let n2 = g.add_node("B", "b", "work").unwrap();
        g.add_edge(&n1.id, &n2.id, "link", 1.0).unwrap();

        g.submit_response_feedback(
            "conv-1", "What is X?", "X is Y", 1,
            &[n1.id.clone(), n2.id.clone()], "mistral",
        ).unwrap();

        let count = g.get_feedback_count().unwrap();
        assert!(count >= 1, "feedback count should be ≥1");
    }

    #[test]
    fn test_get_good_examples() {
        let (g, _dir) = test_graph();
        g.submit_response_feedback(
            "conv-1", "Explain Rust ownership", "Rust uses ownership for memory safety", 1,
            &[], "mistral",
        ).unwrap();

        let examples = g.get_good_examples("Rust ownership", 5).unwrap();
        assert!(!examples.is_empty());
        assert!(examples[0].0.contains("Rust"));
    }

    // ─── Hybrid (Semantic + Keyword) Retrieval ─────────────────────────────

    #[test]
    fn test_nodes_missing_embedding_backfill_cycle() {
        let (g, _dir) = test_graph();
        let n = g.add_node("Alpha", "alpha node content for testing", "work").unwrap();
        let missing = g.nodes_missing_embedding(50).unwrap();
        assert!(missing.iter().any(|(id, _, _)| id == &n.id));

        g.set_node_embedding(&n.id, &[1.0, 0.0, 0.0]).unwrap();
        let missing = g.nodes_missing_embedding(50).unwrap();
        assert!(
            !missing.iter().any(|(id, _, _)| id == &n.id),
            "embedded node must leave the backfill queue"
        );
    }

    #[test]
    fn test_query_intent_hybrid_finds_semantic_only_hit() {
        let (g, _dir) = test_graph();
        // Profile node — shares NO ≥4-char keyword with the query "who am i".
        let n = g
            .add_node("User profile", "Manish builds local-first software products", "personal")
            .unwrap();
        g.set_node_embedding(&n.id, &[1.0, 0.0, 0.0]).unwrap();

        // Keyword-only retrieval cannot find it
        let kw = g.query_intent("who am i", "Query", &[]).unwrap();
        assert!(!kw.iter().any(|r| r.node.id == n.id));

        // Hybrid retrieval with a nearby query embedding finds it
        let hy = g
            .query_intent_hybrid("who am i", "Query", &[], Some(&[0.9, 0.1, 0.0]))
            .unwrap();
        assert!(
            hy.iter().any(|r| r.node.id == n.id),
            "semantic-only hit must surface in hybrid retrieval"
        );
    }

    #[test]
    fn test_query_intent_hybrid_none_matches_keyword_path() {
        let (g, _dir) = test_graph();
        g.add_node("Rust notes", "Rust lifetimes and borrowing rules", "learning")
            .unwrap();
        let kw = g.query_intent("Rust lifetimes", "Query", &[]).unwrap();
        let hy = g
            .query_intent_hybrid("Rust lifetimes", "Query", &[], None)
            .unwrap();
        assert_eq!(kw.len(), hy.len(), "None embedding must behave like keyword-only");
    }

    #[test]
    fn test_query_intent_hybrid_ignores_below_noise_floor() {
        let (g, _dir) = test_graph();
        let n = g
            .add_node("Unrelated", "completely different topic entirely", "work")
            .unwrap();
        // Orthogonal embedding → cosine 0.0 < 0.35 floor → must NOT surface
        g.set_node_embedding(&n.id, &[0.0, 1.0, 0.0]).unwrap();
        let hy = g
            .query_intent_hybrid("who am i", "Query", &[], Some(&[1.0, 0.0, 0.0]))
            .unwrap();
        assert!(!hy.iter().any(|r| r.node.id == n.id));
    }

    #[test]
    fn test_pinned_profile_nodes_returns_personal_core_only() {
        let (g, _dir) = test_graph();
        let pin = g
            .add_node_with_layer("Manish (owner)", "Solo builder of 8 products", "personal", "core")
            .unwrap();
        g.add_node_with_layer("Some doc", "regular knowledge content", "document", "knowledge")
            .unwrap();
        g.add_node("Casual note", "personal-ish but context layer", "personal")
            .unwrap();

        let pins = g.pinned_profile_nodes(4).unwrap();
        assert!(pins.iter().any(|p| p.id == pin.id), "personal/core node must be pinned");
        assert!(
            pins.iter().all(|p| p.node_type == "personal" && p.layer == "core"),
            "only personal+core nodes may be pinned"
        );
    }

    // ─── Cognitive Profile ─────────────────────────────────────────────────

    #[test]
    fn test_cognitive_profile_default() {
        let (g, _dir) = test_graph();
        let profile = g.get_cognitive_profile().unwrap();
        assert!((profile.depth - 0.5).abs() < 1e-9);
        assert_eq!(profile.interaction_count, 0);
    }

    #[test]
    fn test_save_and_load_cognitive_profile() {
        let (g, _dir) = test_graph();
        let mut profile = crate::cognitive_profile::CognitiveProfile::default();
        profile.depth = 0.8;
        profile.creativity = 0.9;
        profile.interaction_count = 42;
        g.save_cognitive_profile(&profile).unwrap();

        let loaded = g.get_cognitive_profile().unwrap();
        assert!((loaded.depth - 0.8).abs() < 1e-9);
        assert!((loaded.creativity - 0.9).abs() < 1e-9);
        assert_eq!(loaded.interaction_count, 42);
    }

    // ─── Cognitive Drift ───────────────────────────────────────────────────

    #[test]
    fn test_cognitive_drift_with_no_snapshots() {
        let (g, _dir) = test_graph();
        let drift = g.get_cognitive_drift(4).unwrap();
        assert_eq!(drift.summary, "insufficient_data");
        assert!(drift.weeks_compared <= 1, "should have minimal weeks with no snapshots");
    }

    #[test]
    fn test_cognitive_snapshot_and_drift() {
        let (g, _dir) = test_graph();
        let profile = crate::cognitive_profile::CognitiveProfile {
            depth: 0.6, creativity: 0.4, formality: 0.5,
            technical_level: 0.7, example_preference: 0.3,
            interaction_count: 10, last_updated: String::new(),
        };
        g.save_cognitive_snapshot(&profile).unwrap();

        let drift = g.get_cognitive_drift(4).unwrap();
        assert!(drift.weeks_compared >= 1);
    }

    // ─── Refraction Journal ────────────────────────────────────────────────

    #[test]
    fn test_log_and_get_refraction_insights() {
        let (g, _dir) = test_graph();
        let id = g.log_refraction("test query", "Query", "Direct", "Analytical").unwrap();
        assert!(!id.is_empty());

        g.update_refraction_choice(&id, "Creative").unwrap();

        let insights = g.get_refraction_insights().unwrap();
        assert_eq!(insights.total_refractions, 1);
        assert!(insights.band_distribution.contains_key("Analytical"));
    }

    // ─── Agent Memory ──────────────────────────────────────────────────────

    #[test]
    fn test_store_and_recall_agent_memory() {
        let (g, _dir) = test_graph();
        g.store_agent_memory("reasoner", "last_topic", "Rust async patterns").unwrap();
        g.store_agent_memory("reasoner", "preference", "verbose explanations").unwrap();

        let memories = g.recall_agent_memory("reasoner", 10).unwrap();
        assert_eq!(memories.len(), 2);
    }

    #[test]
    fn test_agent_memory_upsert() {
        let (g, _dir) = test_graph();
        g.store_agent_memory("sentinel", "alert", "v1").unwrap();
        g.store_agent_memory("sentinel", "alert", "v2").unwrap();

        let memories = g.recall_agent_memory("sentinel", 10).unwrap();
        assert_eq!(memories.len(), 1, "upsert should not create duplicates");
        assert_eq!(memories[0].decision, "v2");
    }

    // ─── Domain Profile ────────────────────────────────────────────────────

    #[test]
    fn test_domain_profile_default() {
        let (g, _dir) = test_graph();
        let profile = g.get_domain_profile().unwrap();
        assert_eq!(profile["primary_domain"], "General");
    }

    #[test]
    fn test_save_and_get_domain_profile() {
        let (g, _dir) = test_graph();
        g.save_domain_profile("{\"Medical\":5}", 5, "Medical", 0.85).unwrap();

        let loaded = g.get_domain_profile().unwrap();
        assert_eq!(loaded["primary_domain"], "Medical");
        assert_eq!(loaded["total_queries"], 5);
    }

    // ─── Persist / Load ────────────────────────────────────────────────────

    #[test]
    fn test_persist_and_load() {
        let (g, dir) = test_graph();
        g.add_node("PersistTest", "content to persist", "work").unwrap();

        let export_path = dir.path().join("export.json");
        let msg = g.persist(&export_path).unwrap();
        assert!(msg.contains("1 nodes"));

        // Create a fresh graph and load into it
        let dir2 = tempfile::tempdir().unwrap();
        let g2 = SpectrumGraph::new(dir2.path()).unwrap();
        let load_msg = g2.load(&export_path).unwrap();
        assert!(load_msg.contains("1 new nodes"));

        let (nodes, _) = g2.stats().unwrap();
        assert_eq!(nodes, 1);
    }

    #[test]
    fn test_full_snapshot_and_exports_retain_large_graph() {
        let (g, dir) = test_graph();
        let nodes: Vec<_> = (0..601)
            .map(|i| g.add_node(&format!("Node {i}"), "test content", "note").unwrap())
            .collect();
        for i in 0..nodes.len() {
            for offset in [1, 2] {
                g.add_edge(&nodes[i].id, &nodes[(i + offset) % nodes.len()].id, "related", 1.0).unwrap();
            }
        }
        let snapshot = g.get_full_graph().unwrap();
        assert_eq!(snapshot.nodes.len(), 601);
        assert_eq!(snapshot.edges.len(), 1202);
        assert_eq!(snapshot.stats.node_count, snapshot.nodes.len());
        assert_eq!(snapshot.stats.edge_count, snapshot.edges.len());
        assert!(snapshot.nodes.iter().all(|n| n.connections.len() == 4));
        let ids: HashSet<_> = snapshot.nodes.iter().map(|n| n.id.as_str()).collect();
        assert!(snapshot.edges.iter().all(|e| ids.contains(e.source_id.as_str()) && ids.contains(e.target_id.as_str())));

        let package: serde_json::Value = serde_json::from_str(&g.export_sync_package().unwrap()).unwrap();
        assert_eq!(package["snapshot"]["nodes"].as_array().unwrap().len(), 601);
        assert_eq!(package["snapshot"]["edges"].as_array().unwrap().len(), 1202);
        let export_path = dir.path().join("large-graph.json");
        g.persist(&export_path).unwrap();
        let (restored, _restored_dir) = test_graph();
        restored.load(&export_path).unwrap();
        assert_eq!(restored.stats().unwrap(), (601, 1202));
    }

    #[test]
    fn test_full_snapshot_stays_consistent_during_ingestion_on_another_connection() {
        let (reader, dir) = test_graph();
        let root = reader.add_node("Root", "shared context", "note").unwrap();
        let writer = SpectrumGraph::new(dir.path()).unwrap();
        let ready = std::sync::Arc::new(std::sync::Barrier::new(2));
        let writer_ready = ready.clone();
        let writer_thread = std::thread::spawn(move || {
            let now = Utc::now().to_rfc3339();
            writer_ready.wait();
            for i in 0..200 {
                let tx = writer.conn.unchecked_transaction().unwrap();
                let node_id = format!("concurrent-node-{i}");
                tx.execute(
                    "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
                     VALUES (?1, ?1, 'concurrent fact', 'note', 'context', 0, ?2, ?2, ?2)",
                    params![node_id, now],
                ).unwrap();
                tx.execute(
                    "INSERT INTO edges (id, source_id, target_id, relation, weight, momentum, reinforcements, last_reinforced, created_at)
                     VALUES (?1, ?2, ?3, 'related', 1.0, 0.0, 0, ?4, ?4)",
                    params![format!("concurrent-edge-{i}"), root.id, node_id, now],
                ).unwrap();
                tx.commit().unwrap();
                std::thread::yield_now();
            }
        });
        ready.wait();
        for _ in 0..100 {
            let snapshot = reader.get_full_graph().unwrap();
            assert_eq!(snapshot.nodes.len(), snapshot.stats.node_count);
            assert_eq!(snapshot.edges.len(), snapshot.stats.edge_count);
            assert_eq!(snapshot.nodes.len(), snapshot.edges.len() + 1);
            let node_ids: HashSet<_> = snapshot.nodes.iter().map(|node| node.id.as_str()).collect();
            for edge in &snapshot.edges {
                assert!(node_ids.contains(edge.source_id.as_str()));
                assert!(node_ids.contains(edge.target_id.as_str()));
            }
            for node in &snapshot.nodes {
                let neighbors: HashSet<_> = snapshot.edges.iter().filter_map(|edge| {
                    if edge.source_id == node.id { Some(edge.target_id.as_str()) }
                    else if edge.target_id == node.id { Some(edge.source_id.as_str()) }
                    else { None }
                }).collect();
                assert_eq!(neighbors, node.connections.iter().map(String::as_str).collect());
            }
        }
        writer_thread.join().unwrap();
        assert_eq!(reader.stats().unwrap(), (201, 200));
    }

    #[test]
    fn test_import_snapshot_preserves_ids_metadata_relationships_and_is_idempotent() {
        let (source, _source_dir) = test_graph();
        let a = source.add_node_with_layer("A", "first fact", "note", "core").unwrap();
        let b = source.add_node("B", "second fact", "work").unwrap();
        let edge = source.add_edge(&a.id, &b.id, "supports", 2.5).unwrap();
        source.update_edge_weight(&edge.id, 1.0).unwrap();
        let snapshot = source.get_full_graph().unwrap();
        let (target, _target_dir) = test_graph();
        assert_eq!(target.import_snapshot(&snapshot).unwrap(), (2, 1));
        assert_eq!(serde_json::to_value(target.get_full_graph().unwrap()).unwrap(), serde_json::to_value(&snapshot).unwrap());
        assert_eq!(target.import_snapshot(&snapshot).unwrap(), (0, 0));
        assert_eq!(serde_json::to_value(target.get_full_graph().unwrap()).unwrap(), serde_json::to_value(&snapshot).unwrap());
    }

    #[test]
    fn test_import_snapshot_rejects_each_node_conflict_and_rolls_back_prior_inserts() {
        let (target, _target_dir) = test_graph();
        target.add_node("Local note", "local content", "note").unwrap();
        let original = target.get_full_graph().unwrap();
        let before = serde_json::to_value(&original).unwrap();
        for field in ["label", "content", "node_type", "layer"] {
            let mut incoming = original.clone();
            let mut new_node = incoming.nodes[0].clone();
            new_node.id = format!("new-before-{field}-conflict");
            new_node.label = "Incoming note".into();
            let conflict = &mut incoming.nodes[0];
            match field {
                "label" => conflict.label = "Different title".into(),
                "content" => conflict.content = "Different content".into(),
                "node_type" => conflict.node_type = "document".into(),
                "layer" => conflict.layer = "core".into(),
                _ => unreachable!(),
            }
            incoming.nodes.insert(0, new_node);
            let error = target.import_snapshot(&incoming).unwrap_err().to_string();
            assert!(error.contains("existing node ID"), "missing conflict error for {field}");
            assert_eq!(serde_json::to_value(target.get_full_graph().unwrap()).unwrap(), before,
                "{field} conflict must roll back all preceding inserts");
        }
    }

    #[test]
    fn test_import_snapshot_rejects_each_edge_conflict_and_rolls_back_prior_inserts() {
        let (target, _target_dir) = test_graph();
        let a = target.add_node("First", "first fact", "note").unwrap();
        let b = target.add_node("Second", "second fact", "note").unwrap();
        target.add_edge(&a.id, &b.id, "supports", 1.0).unwrap();
        let original = target.get_full_graph().unwrap();
        let before = serde_json::to_value(&original).unwrap();
        for field in ["source_id", "target_id", "relation"] {
            let mut incoming = original.clone();
            let mut new_node = incoming.nodes[0].clone();
            new_node.id = format!("new-before-{field}-conflict");
            new_node.label = "Incoming note".into();
            let mut new_edge = incoming.edges[0].clone();
            new_edge.id = format!("new-edge-before-{field}-conflict");
            new_edge.target_id = new_node.id.clone();
            incoming.nodes.push(new_node);
            let conflict = &mut incoming.edges[0];
            match field {
                "source_id" => conflict.source_id = b.id.clone(),
                "target_id" => conflict.target_id = a.id.clone(),
                "relation" => conflict.relation = "contradicts".into(),
                _ => unreachable!(),
            }
            incoming.edges.insert(0, new_edge);
            let error = target.import_snapshot(&incoming).unwrap_err().to_string();
            assert!(error.contains("existing relationship ID"), "missing conflict error for {field}");
            assert_eq!(serde_json::to_value(target.get_full_graph().unwrap()).unwrap(), before,
                "{field} conflict must roll back preceding node and relationship inserts");
        }
    }

    #[test]
    fn test_import_snapshot_keeps_compatible_local_metadata_on_repeated_import() {
        let (target, _target_dir) = test_graph();
        let a = target.add_node("First", "first fact", "note").unwrap();
        let b = target.add_node("Second", "second fact", "note").unwrap();
        target.add_edge(&a.id, &b.id, "supports", 1.0).unwrap();
        let original = target.get_full_graph().unwrap();
        let before = serde_json::to_value(&original).unwrap();
        let mut incoming = original;
        for node in &mut incoming.nodes {
            node.access_count = 99;
            node.last_accessed = "2099-01-01T00:00:00Z".into();
            node.created_at = "2001-01-01T00:00:00Z".into();
            node.updated_at = "2099-01-01T00:00:00Z".into();
        }
        incoming.edges[0].weight = 9.0;
        incoming.edges[0].momentum = 0.7;
        incoming.edges[0].reinforcements = 99;
        incoming.edges[0].last_reinforced = "2099-01-01T00:00:00Z".into();
        incoming.edges[0].created_at = "2001-01-01T00:00:00Z".into();
        for _ in 0..2 {
            assert_eq!(target.import_snapshot(&incoming).unwrap(), (0, 0));
            assert_eq!(serde_json::to_value(target.get_full_graph().unwrap()).unwrap(), before);
        }
    }

    #[test]
    fn test_import_snapshot_rejects_invalid_identity_and_dangling_relationships() {
        let (source, _source_dir) = test_graph();
        let a = source.add_node("A", "first fact", "note").unwrap();
        let b = source.add_node("B", "second fact", "note").unwrap();
        source.add_edge(&a.id, &b.id, "supports", 1.0).unwrap();
        let original = source.get_full_graph().unwrap();
        let (target, _target_dir) = test_graph();
        let mut duplicate = original.clone();
        duplicate.nodes.push(duplicate.nodes[0].clone());
        assert!(target.import_snapshot(&duplicate).is_err());
        let mut dangling = original.clone();
        dangling.edges[0].target_id = "missing-node".into();
        assert!(target.import_snapshot(&dangling).is_err());
        let mut duplicate_edge = original;
        duplicate_edge.edges.push(duplicate_edge.edges[0].clone());
        assert!(target.import_snapshot(&duplicate_edge).is_err());
        assert_eq!(target.stats().unwrap(), (0, 0));
    }

    #[test]
    fn test_import_snapshot_rolls_back_nodes_when_relationship_insert_fails() {
        let (source, _source_dir) = test_graph();
        let a = source.add_node("A", "first fact", "note").unwrap();
        let b = source.add_node("B", "second fact", "note").unwrap();
        source.add_edge(&a.id, &b.id, "supports", 1.0).unwrap();
        let (target, _target_dir) = test_graph();
        target.add_node("Existing", "keep this", "work").unwrap();
        let before = serde_json::to_value(target.get_full_graph().unwrap()).unwrap();
        target.conn.execute_batch(
            "CREATE TRIGGER reject_import_edge BEFORE INSERT ON edges
             BEGIN SELECT RAISE(ABORT, 'injected edge failure'); END;",
        ).unwrap();
        assert!(target.import_snapshot(&source.get_full_graph().unwrap()).is_err());
        assert_eq!(serde_json::to_value(target.get_full_graph().unwrap()).unwrap(), before);
    }

    // ─── Anticipate Needs ──────────────────────────────────────────────────

    #[test]
    fn test_anticipate_needs_empty_graph() {
        let (g, _dir) = test_graph();
        let needs = g.anticipate_needs().unwrap();
        assert!(needs.is_empty(), "empty graph should produce no needs");
    }

    // ─── Proactive Suggestions ─────────────────────────────────────────────

    #[test]
    fn test_proactive_suggestions_empty_graph() {
        let (g, _dir) = test_graph();
        let suggestions = g.generate_proactive_suggestions().unwrap();
        assert!(suggestions.is_empty());
    }

    #[test]
    fn test_legacy_suggestions_do_not_generate_more_cards_or_promote_themselves() {
        let (g, _dir) = test_graph();
        let legacy_a = g.add_node_with_layer("Explore releases", "unaccepted generated prompt", "suggestion", "ephemeral").unwrap();
        let legacy_b = g.add_node_with_layer("Plan releases", "another unaccepted generated prompt", "suggestion", "ephemeral").unwrap();
        let orphan = g.add_node_with_layer("Review releases", "unaccepted orphan prompt", "suggestion", "ephemeral").unwrap();
        let accepted = g.add_node("Release decision", "accepted user note", "note").unwrap();
        for (source, target) in [(&legacy_a.id, &legacy_b.id), (&legacy_a.id, &accepted.id)] {
            let edge = g.add_edge(source, target, "related", 2.0).unwrap();
            g.update_edge_weight(&edge.id, 1.0).unwrap();
        }
        g.conn.execute("UPDATE nodes SET access_count = 20 WHERE node_type = 'suggestion'", []).unwrap();
        g.conn.execute(
            "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
             SELECT 'legacy-duplicate', label, content, node_type, layer, access_count, last_accessed, created_at, updated_at
             FROM nodes WHERE id = ?1",
            params![legacy_a.id],
        ).unwrap();
        let before = serde_json::to_value(g.get_full_graph().unwrap()).unwrap();
        for _ in 0..20 {
            assert!(g.generate_proactive_suggestions().unwrap().is_empty());
            assert!(g.anticipate_needs().unwrap().is_empty());
            assert!(g.predict_edges(10).unwrap().is_empty());
        }
        assert_eq!(g.promote_active_nodes().unwrap(), 0);
        assert_eq!(g.deduplicate_nodes().unwrap(), 0);
        assert_eq!(serde_json::to_value(g.get_full_graph().unwrap()).unwrap(), before);
        assert_eq!(g.get_node_without_access(&orphan.id).unwrap().unwrap().layer, "ephemeral");
    }

    #[test]
    fn test_legacy_suggestions_remain_stored_but_are_not_model_retrieval_evidence() {
        let (g, _dir) = test_graph();
        let accepted = g.add_node("Release decision", "accepted rollout decision", "note").unwrap();
        let accepted_unembedded = g.add_node("Approved checklist", "accepted operational checklist", "note").unwrap();
        let keyword = g.add_node("Release proposal", "generated rollout prompt", "suggestion").unwrap();
        let neighbor = g.add_node("Unaccepted action", "generated follow-up prompt", "suggestion").unwrap();
        let unembedded = g.add_node("Unaccepted reminder", "generated reminder", "suggestion").unwrap();
        g.add_edge(&accepted.id, &neighbor.id, "related", 2.0).unwrap();
        for id in [&accepted.id, &keyword.id, &neighbor.id] {
            g.set_node_embedding(id, &[1.0, 0.0]).unwrap();
        }
        let before = serde_json::to_value(g.get_full_graph().unwrap()).unwrap();
        let context = g.query_intent_hybrid("Release", "question", &[], Some(&[1.0, 0.0])).unwrap();
        assert_eq!(context.iter().map(|result| result.node.id.as_str()).collect::<Vec<_>>(), vec![accepted.id.as_str()]);
        assert_eq!(g.vector_search(&[1.0, 0.0], 10).unwrap().len(), 1);
        assert_eq!(g.nodes_missing_embedding(20).unwrap().iter().map(|node| node.0.as_str()).collect::<Vec<_>>(), vec![accepted_unembedded.id.as_str()]);
        assert_eq!(serde_json::to_value(g.get_full_graph().unwrap()).unwrap(), before);
        // Historical cards stay inspectable/exportable; none are deleted.
        assert!(g.get_node_without_access(&unembedded.id).unwrap().is_some());
        assert_eq!(g.stats().unwrap().0, 5);
    }

    // ─── Strengthen Related Edges ──────────────────────────────────────────

    #[test]
    fn test_strengthen_related_edges() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("Rust Patterns", "ownership", "learning").unwrap();
        let n2 = g.add_node("Rust Async", "futures", "learning").unwrap();
        g.add_edge(&n1.id, &n2.id, "related", 1.0).unwrap();

        let count = g.strengthen_related_edges(&["rust".to_string()]).unwrap();
        assert!(count >= 1, "should strengthen at least 1 edge");
    }

    #[test]
    fn test_strengthen_empty_keywords() {
        let (g, _dir) = test_graph();
        let count = g.strengthen_related_edges(&[]).unwrap();
        assert_eq!(count, 0);
    }

    // ─── Promote Active Nodes ──────────────────────────────────────────────

    #[test]
    fn test_promote_active_nodes() {
        let (g, _dir) = test_graph();
        let now = Utc::now().to_rfc3339();
        // Insert an ephemeral node with access_count >= 3
        g.conn.execute(
            "INSERT INTO nodes (id, label, content, node_type, layer, access_count, last_accessed, created_at, updated_at)
             VALUES ('promo-1', 'Promoted', 'content', 'note', 'ephemeral', 5, ?1, ?1, ?1)",
            params![now],
        ).unwrap();

        let promoted = g.promote_active_nodes().unwrap();
        assert_eq!(promoted, 1);

        let node = g.get_node("promo-1").unwrap().unwrap();
        assert_eq!(node.layer, "context");
    }

    // ─── Decay All Edges ───────────────────────────────────────────────────

    #[test]
    fn test_decay_all_edges_no_change_for_recent() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "work").unwrap();
        let n2 = g.add_node("B", "b", "work").unwrap();
        g.add_edge(&n1.id, &n2.id, "link", 1.0).unwrap();

        // Recently created edges should have negligible decay
        let updated = g.decay_all_edges().unwrap();
        assert_eq!(updated, 0, "recently created edges should not decay");
    }

    // ─── Edge Prophecy ─────────────────────────────────────────────────────

    #[test]
    fn test_predict_edges_same_domain() {
        let (g, _dir) = test_graph();
        g.add_node("React Hooks", "useState useEffect custom hooks", "learning").unwrap();
        g.add_node("React Context", "useContext provider custom hooks", "learning").unwrap();

        let predictions = g.predict_edges(5).unwrap();
        // Both are "learning" type with shared words — should predict a link
        assert!(!predictions.is_empty(), "should predict at least one edge");
    }

    #[test]
    fn test_confirm_predicted_edge() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "work").unwrap();
        let n2 = g.add_node("B", "b", "work").unwrap();

        let edge = g.confirm_predicted_edge(&n1.id, &n2.id).unwrap();
        assert_eq!(edge.relation, "predicted_confirmed");
        let (_, edge_count) = g.stats().unwrap();
        assert_eq!(edge_count, 1);
    }

    #[test]
    fn test_dismiss_predicted_edge() {
        let (g, _dir) = test_graph();
        let n1 = g.add_node("A", "a", "work").unwrap();
        let n2 = g.add_node("B", "b", "work").unwrap();
        g.dismiss_predicted_edge(&n1.id, &n2.id).unwrap();

        // After dismissal, predict_edges should exclude this pair
        let predictions = g.predict_edges(10).unwrap();
        let found = predictions.iter().any(|p|
            (p.source_id == n1.id && p.target_id == n2.id)
            || (p.source_id == n2.id && p.target_id == n1.id)
        );
        assert!(!found, "dismissed prediction should not appear again");
    }

    // ─── Model Performance ─────────────────────────────────────────────────

    #[test]
    fn test_store_model_performance() {
        let (g, _dir) = test_graph();
        g.store_model_performance("mistral", "General", 150.0, 0.8, "Query").unwrap();
        g.store_model_performance("llama3", "Medical", 200.0, 0.9, "Analyze").unwrap();
        // Should not error — just verifies storage works
    }

    // ─── Daily Brief ───────────────────────────────────────────────────────

    #[test]
    fn test_daily_brief_empty_graph() {
        let (g, _dir) = test_graph();
        let brief = g.get_daily_brief().unwrap();
        assert_eq!(brief["total_nodes"], 0);
        assert_eq!(brief["total_edges"], 0);
    }

    // ─── Merge / Diff ──────────────────────────────────────────────────────

    #[test]
    fn test_merge_graph_adds_new_nodes() {
        let (g, _dir) = test_graph();
        let now = Utc::now().to_rfc3339();

        let incoming = GraphSnapshot {
            nodes: vec![SpectrumNode {
                id: "remote-1".into(), label: "Remote Node".into(),
                content: "from another device".into(), node_type: "note".into(),
                layer: "context".into(), access_count: 1,
                last_accessed: now.clone(), created_at: now.clone(),
                updated_at: now.clone(), connections: vec![],
            }],
            edges: vec![],
            stats: GraphMetrics {
                node_count: 1, edge_count: 0, avg_edge_weight: 0.0,
                strongest_edge_weight: 0.0, facet_distribution: HashMap::new(),
                most_connected_node: None, graph_density: 0.0,
            },
        };

        let result = g.merge_graph(&incoming, &MergeStrategy::Latest).unwrap();
        assert!(result.success);
        assert_eq!(result.nodes_added, 1);

        let (count, _) = g.stats().unwrap();
        assert_eq!(count, 1);
    }

    // ─── Export Sync Package ───────────────────────────────────────────────

    #[test]
    fn test_export_sync_package() {
        let (g, _dir) = test_graph();
        g.add_node("Sync Test", "content", "note").unwrap();
        let json = g.export_sync_package().unwrap();
        assert!(json.contains("prismos-sync-v1"));
        assert!(json.contains("Sync Test"));
    }

    // ─── Cosine Similarity ─────────────────────────────────────────────────

    #[test]
    fn test_cosine_similarity_identical() {
        let a = vec![1.0, 0.0, 0.0];
        let sim = cosine_similarity(&a, &a);
        assert!((sim - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_cosine_similarity_orthogonal() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        let sim = cosine_similarity(&a, &b);
        assert!(sim.abs() < 1e-9, "orthogonal vectors should have similarity ~0");
    }

    #[test]
    fn test_cosine_similarity_empty() {
        let sim = cosine_similarity(&[], &[]);
        assert!((sim - 0.0).abs() < 1e-9);
    }

    // ─── Recent Intents ────────────────────────────────────────────────────

    #[test]
    fn follow_up_retrieval_logs_only_the_users_own_words() {
        let (g, _dir) = test_graph();
        g.query_intent_hybrid_logged(
            "How does photosynthesis work? why does that matter?",
            "why does that matter?",
            "Query",
            &[],
            None,
        )
        .unwrap();
        let logged: Vec<String> = g.get_recent_intents(1).unwrap().into_iter().map(|r| r.0).collect();
        assert_eq!(logged, vec!["why does that matter?".to_string()]);
    }

    #[test]
    fn test_get_recent_intents() {
        let (g, _dir) = test_graph();
        g.query_intent("test query", "Query", &[]).unwrap(); // logs an intent
        let intents = g.get_recent_intents(7).unwrap();
        assert!(!intents.is_empty());
    }

    // ─── Thought Currents ──────────────────────────────────────────────────

    #[test]
    fn test_thought_currents_empty_graph() {
        let (g, _dir) = test_graph();
        let currents = g.get_thought_currents().unwrap();
        assert!(currents.is_empty(), "empty graph should have no thought currents");
    }
}
