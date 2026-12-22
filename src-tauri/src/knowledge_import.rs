//! Explicit, local-only import of reviewed Markdown knowledge packs.
//!
//! A manifest binds each reviewed document to its SHA-256 digest. Preflight
//! reads and validates the complete pack before opening the graph. Dry runs
//! never open SQLite. Applying a source uses the graph's atomic, idempotent
//! source-indexing API; a failed run can be retried without duplicating nodes.

use crate::{doc_chunker, spectrum_graph::SpectrumGraph};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const FORMAT: &str = "prismos-knowledge-pack-v1";
const MAX_DOCUMENTS: usize = 64;
const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
const MAX_PACK_BYTES: usize = 8 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
    DryRun,
    Apply,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PackManifest {
    format: String,
    pack_id: String,
    documents: Vec<ReviewedDocument>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewedDocument {
    file: String,
    reviewed: bool,
    sha256: String,
}

#[derive(Debug, Serialize)]
pub struct SourceImportReport {
    pub source: String,
    pub chunks: usize,
    /// Empty on dry runs: no persistent nodes have been created.
    pub chunk_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct PackImportReport {
    pub mode: String,
    pub pack_id: String,
    /// Sources processed, including unchanged sources on repeated imports.
    pub documents: usize,
    pub chunks: usize,
    pub sources: Vec<SourceImportReport>,
}

struct PreparedPack {
    app_dir: PathBuf,
    pack_id: String,
    documents: Vec<doc_chunker::ChunkedDocument>,
}

fn existing_directory(path: &Path, description: &str) -> Result<PathBuf, String> {
    let metadata = path
        .symlink_metadata()
        .map_err(|_| format!("{description} must already exist"))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(format!(
            "{description} must be a real directory, not a symbolic link"
        ));
    }
    path.canonicalize()
        .map_err(|_| format!("Cannot resolve {description}"))
}

fn read_regular_utf8(path: &Path, limit: usize, description: &str) -> Result<String, String> {
    let metadata = path
        .symlink_metadata()
        .map_err(|_| format!("Missing {description}"))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!(
            "{description} must be a regular file, not a symbolic link"
        ));
    }
    if metadata.len() > limit as u64 {
        return Err(format!("{description} exceeds its {limit}-byte limit"));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| format!("Cannot read {description}"))?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("Cannot read {description}"))?;
    if bytes.len() > limit {
        return Err(format!("{description} exceeds its {limit}-byte limit"));
    }
    String::from_utf8(bytes).map_err(|_| format!("{description} must be UTF-8 text"))
}

fn validate_database_targets(app_dir: &Path) -> Result<(), String> {
    for name in [
        "spectrum_graph.db",
        "spectrum_graph.db-wal",
        "spectrum_graph.db-shm",
        "spectrum_graph.db-journal",
    ] {
        match app_dir.join(name).symlink_metadata() {
            Ok(metadata) if !metadata.is_file() || metadata.file_type().is_symlink() => {
                return Err(format!("Refusing non-regular database target: {name}"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(format!("Cannot inspect database target: {name}")),
        }
    }
    Ok(())
}

fn prepare_pack(app_dir: &Path, pack_dir: &Path) -> Result<PreparedPack, String> {
    let app_dir = existing_directory(app_dir, "App directory")?;
    let pack_dir = existing_directory(pack_dir, "Pack directory")?;
    if app_dir == pack_dir {
        return Err("App directory and pack directory must be separate".into());
    }
    validate_database_targets(&app_dir)?;
    let manifest_text = read_regular_utf8(
        &pack_dir.join("manifest.json"),
        MAX_MANIFEST_BYTES,
        "manifest.json",
    )?;
    let manifest: PackManifest = serde_json::from_str(&manifest_text)
        .map_err(|error| format!("Invalid knowledge manifest: {error}"))?;
    if manifest.format != FORMAT {
        return Err(format!("Manifest format must be {FORMAT}"));
    }
    if manifest.pack_id.is_empty()
        || manifest.pack_id.len() > 80
        || !manifest
            .pack_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || !manifest.pack_id.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err("pack_id must contain 1–80 lowercase letters, digits or hyphens and start with a letter or digit".into());
    }
    if manifest.documents.is_empty() || manifest.documents.len() > MAX_DOCUMENTS {
        return Err(format!(
            "Manifest must list 1–{MAX_DOCUMENTS} reviewed Markdown documents"
        ));
    }

    let mut listed = HashSet::new();
    let mut total_bytes = 0usize;
    let mut documents = Vec::with_capacity(manifest.documents.len());
    for entry in &manifest.documents {
        // Flat portable basenames make source identity independent of private
        // machine paths and prevent traversal, URI escaping and OS aliases.
        if entry.file.len() > 120
            || !entry.file.ends_with(".md")
            || entry.file.starts_with('.')
            || !entry.file.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
            })
            || entry.file.contains("..")
            || !listed.insert(entry.file.clone())
        {
            return Err(
                "Manifest files must be unique lowercase Markdown basenames without paths".into(),
            );
        }
        if !entry.reviewed {
            return Err(format!("Document is not marked reviewed: {}", entry.file));
        }
        if entry.sha256.len() != 64
            || !entry
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(format!(
                "Document requires a lowercase SHA-256 digest: {}",
                entry.file
            ));
        }
        let text = read_regular_utf8(&pack_dir.join(&entry.file), MAX_DOCUMENT_BYTES, &entry.file)?;
        if text.trim().is_empty() || text.contains('\0') {
            return Err(format!(
                "Document must contain nonempty Markdown text: {}",
                entry.file
            ));
        }
        let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
        if digest != entry.sha256 {
            return Err(format!(
                "Review digest mismatch for {}; review the current text before importing",
                entry.file
            ));
        }
        total_bytes += text.len();
        if total_bytes > MAX_PACK_BYTES {
            return Err(format!(
                "Knowledge pack exceeds its {MAX_PACK_BYTES}-byte limit"
            ));
        }
        let source = format!("knowledge-pack://{}/{}", manifest.pack_id, entry.file);
        documents.push(doc_chunker::chunk_document(&text, &source));
    }

    // An unlisted Markdown file should not silently look like imported
    // knowledge. A flat pack also has no recursive or symbolic-link surprises.
    for result in fs::read_dir(&pack_dir).map_err(|_| "Cannot list pack directory")? {
        let entry = result.map_err(|_| "Cannot inspect pack entry")?;
        let file_type = entry.file_type().map_err(|_| "Cannot inspect pack entry")?;
        if file_type.is_symlink() || !file_type.is_file() {
            return Err("Pack directory must contain only regular files; nested directories and symbolic links are not accepted".into());
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err("Pack filenames must be valid UTF-8".into());
        };
        if name.to_ascii_lowercase().ends_with(".md") && !listed.contains(name) {
            return Err(format!("Unlisted Markdown document in pack: {name}"));
        }
    }
    Ok(PreparedPack {
        app_dir,
        pack_id: manifest.pack_id,
        documents,
    })
}

/// Import a manifest-reviewed local pack. This function never fetches sources,
/// contacts a model, trains weights, or prints document contents. `reviewed`
/// records the pack author's review; it is not independent fact verification.
pub fn import_pack(
    app_dir: &Path,
    pack_dir: &Path,
    mode: ImportMode,
) -> Result<PackImportReport, String> {
    let pack = prepare_pack(app_dir, pack_dir)?;
    let mut report = PackImportReport {
        mode: if mode == ImportMode::Apply {
            "apply"
        } else {
            "dry-run"
        }
        .into(),
        pack_id: pack.pack_id,
        documents: pack.documents.len(),
        chunks: pack
            .documents
            .iter()
            .map(|document| document.chunks.len())
            .sum(),
        sources: Vec::new(),
    };
    if mode == ImportMode::DryRun {
        report.sources = pack
            .documents
            .iter()
            .map(|document| SourceImportReport {
                source: document.source.clone(),
                chunks: document.chunks.len(),
                chunk_ids: Vec::new(),
            })
            .collect();
        return Ok(report);
    }

    // Preflight is complete. No database was opened before this point.
    validate_database_targets(&pack.app_dir)?;
    let graph = SpectrumGraph::new(&pack.app_dir)
        .map_err(|error| format!("Cannot open local knowledge graph: {error}"))?;
    for (index, document) in pack.documents.iter().enumerate() {
        let ids = doc_chunker::index_chunks_to_graph(&graph, document).map_err(|error| {
            format!("Import failed for {} after {index} source(s): {error}. Completed sources are safe to reimport.", document.source)
        })?;
        report.sources.push(SourceImportReport {
            source: document.source.clone(),
            chunks: ids.len(),
            chunk_ids: ids,
        });
    }
    Ok(report)
}

/// A passage found in the local graph for a question.
#[derive(Debug, Serialize)]
pub struct RetrievedPassage {
    pub label: String,
    pub content: String,
    pub score: f64,
}

/// Keyword retrieval over indexed source text (document chunks), through the
/// same `query_intent` path the app uses for chat context. Used to check that
/// an imported pack can actually be found. It never creates a database, never
/// contacts a model or the network, and only reads nodes; the graph itself
/// records the query in its local intent log, as it does for every chat.
pub fn retrieve_passages(
    app_dir: &Path,
    question: &str,
    limit: usize,
) -> Result<Vec<RetrievedPassage>, String> {
    let app_dir = existing_directory(app_dir, "App directory")?;
    validate_database_targets(&app_dir)?;
    let database = app_dir.join("spectrum_graph.db");
    if !database.is_file() {
        return Err("No knowledge graph in that app directory; import a pack first".into());
    }
    let graph = SpectrumGraph::new(&app_dir)
        .map_err(|error| format!("Cannot open local knowledge graph: {error}"))?;
    let hits = graph
        .query_doc_chunks(question, limit)
        .map_err(|error| format!("Retrieval failed: {error}"))?;
    Ok(hits
        .into_iter()
        .map(|hit| RetrievedPassage {
            label: hit.node.label,
            content: hit.node.content,
            score: hit.relevance_score,
        })
        .collect())
}

/// Labels of what an ordinary chat turn would put in front of the model for
/// this question: the general top 20 across every kind of node.
pub fn chat_context_labels(app_dir: &Path, question: &str) -> Result<Vec<String>, String> {
    let app_dir = existing_directory(app_dir, "App directory")?;
    validate_database_targets(&app_dir)?;
    if !app_dir.join("spectrum_graph.db").is_file() {
        return Err("No knowledge graph in that app directory; import a pack first".into());
    }
    let graph = SpectrumGraph::new(&app_dir)
        .map_err(|error| format!("Cannot open local knowledge graph: {error}"))?;
    let hits = graph
        .query_intent(question, "query", &[])
        .map_err(|error| format!("Retrieval failed: {error}"))?;
    Ok(hits.into_iter().map(|hit| hit.node.label).collect())
}

/// Library retrieval exactly as the app's research lane does it: keyword
/// passages fused with the question's semantic neighbours. Embeds the question
/// through the loopback embedding model and fails loudly if it is unavailable,
/// so an evaluation never silently degrades to keyword-only.
pub async fn retrieve_passages_hybrid(
    app_dir: &Path,
    question: &str,
    limit: usize,
) -> Result<Vec<RetrievedPassage>, String> {
    let app_dir = existing_directory(app_dir, "App directory")?;
    validate_database_targets(&app_dir)?;
    if !app_dir.join("spectrum_graph.db").is_file() {
        return Err("No knowledge graph in that app directory; import a pack first".into());
    }
    let embedding = crate::ollama_bridge::embed(question, None)
        .await
        .map_err(|error| format!("Embedding the question failed: {error}"))?;
    let graph = SpectrumGraph::new(&app_dir)
        .map_err(|error| format!("Cannot open local knowledge graph: {error}"))?;
    let hits = graph
        .query_doc_chunks_hybrid(question, limit, Some(&embedding))
        .map_err(|error| format!("Retrieval failed: {error}"))?;
    Ok(hits
        .into_iter()
        .map(|hit| RetrievedPassage { label: hit.node.label, content: hit.node.content, score: hit.relevance_score })
        .collect())
}

/// The chat path's retrieval: keyword `query_intent` merged with vector
/// neighbours (`query_intent_hybrid`), as `refract` does on every chat turn.
pub async fn chat_context_labels_hybrid(app_dir: &Path, question: &str) -> Result<Vec<String>, String> {
    let app_dir = existing_directory(app_dir, "App directory")?;
    validate_database_targets(&app_dir)?;
    if !app_dir.join("spectrum_graph.db").is_file() {
        return Err("No knowledge graph in that app directory; import a pack first".into());
    }
    let embedding = crate::ollama_bridge::embed(question, None)
        .await
        .map_err(|error| format!("Embedding the question failed: {error}"))?;
    let graph = SpectrumGraph::new(&app_dir)
        .map_err(|error| format!("Cannot open local knowledge graph: {error}"))?;
    let hits = graph
        .query_intent_hybrid(question, "query", &[], Some(&embedding))
        .map_err(|error| format!("Retrieval failed: {error}"))?;
    Ok(hits.into_iter().map(|hit| hit.node.label).collect())
}

// ─── On-demand folder indexing (no background watcher) ─────────────────────────

#[derive(Debug, Serialize)]
pub struct SkippedFile {
    pub file: String,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct FolderIndexReport {
    pub mode: String,
    pub folder: String,
    pub files_found: usize,
    /// Files chunked into the graph (0 on dry runs).
    pub files_indexed: usize,
    pub chunks: usize,
    /// Older single-node 4 KB previews of the same files, superseded by full text.
    pub legacy_previews_retired: usize,
    pub skipped: Vec<SkippedFile>,
}

/// Index a folder of the user's own text documents once, on demand — the same
/// scan rules and chunking the in-app watcher uses, without a background
/// watcher. Idempotent per file path. Dry runs never open the database. The
/// report names files and counts, never their contents.
pub fn index_folder(app_dir: &Path, folder: &Path, mode: ImportMode) -> Result<FolderIndexReport, String> {
    let app_dir = existing_directory(app_dir, "App directory")?;
    let folder = existing_directory(folder, "Folder to index")?;
    let files = crate::file_indexer::FileIndexer::scan_folder(&folder);
    let mut report = FolderIndexReport {
        mode: if mode == ImportMode::Apply { "apply" } else { "dry-run" }.into(),
        folder: folder.display().to_string(),
        files_found: files.len(),
        files_indexed: 0,
        chunks: 0,
        legacy_previews_retired: 0,
        skipped: Vec::new(),
    };
    if mode == ImportMode::DryRun {
        return Ok(report);
    }
    validate_database_targets(&app_dir)?;
    let graph = SpectrumGraph::new(&app_dir)
        .map_err(|error| format!("Cannot open local knowledge graph: {error}"))?;
    for path in &files {
        let name = path.strip_prefix(&folder).unwrap_or(path).display().to_string();
        match crate::file_indexer::FileIndexer::ingest_file(path, &graph) {
            Ok((indexed, chunks)) => {
                report.files_indexed += 1;
                report.chunks += chunks;
                report.legacy_previews_retired += graph
                    .retire_legacy_file_preview(&indexed.path)
                    .map_err(|error| format!("Cannot retire superseded preview: {error}"))?;
            }
            Err(reason) => report.skipped.push(SkippedFile { file: name, reason }),
        }
    }
    Ok(report)
}

// ─── Embedding backfill (loopback Ollama only, explicit opt-in) ────────────────

#[derive(Debug, Serialize)]
pub struct EmbedReport {
    pub mode: String,
    /// Nodes given a vector in this run (0 on dry runs).
    pub embedded: usize,
    /// Nodes still without a vector afterwards.
    pub remaining: usize,
    pub dimension: Option<usize>,
    /// Why the run stopped before `remaining` reached zero, if it did.
    pub stopped_early: Option<String>,
}

/// Give every graph node without a vector one, using the loopback Ollama
/// daemon's embedding model and the exact recipe the chat path uses for its
/// 12-nodes-per-query backfill — so freshly fed knowledge is semantically
/// searchable at once. `limit` bounds the run. Dry runs only count.
pub async fn embed_missing(app_dir: &Path, limit: usize, mode: ImportMode) -> Result<EmbedReport, String> {
    embed_missing_with(app_dir, limit, mode, |text| async move {
        crate::ollama_bridge::embed(&text, None)
            .await
            .map_err(|error| error.to_string())
    })
    .await
}

pub(crate) async fn embed_missing_with<F, Fut>(
    app_dir: &Path,
    limit: usize,
    mode: ImportMode,
    mut embed: F,
) -> Result<EmbedReport, String>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<f64>, String>>,
{
    let app_dir = existing_directory(app_dir, "App directory")?;
    validate_database_targets(&app_dir)?;
    if !app_dir.join("spectrum_graph.db").is_file() {
        return Err("No local knowledge graph in this app directory".into());
    }
    let graph = SpectrumGraph::new(&app_dir)
        .map_err(|error| format!("Cannot open local knowledge graph: {error}"))?;
    let stored = graph.stored_embedding_dimension().map_err(|e| e.to_string())?;
    let mut report = EmbedReport {
        mode: if mode == ImportMode::Apply { "apply" } else { "dry-run" }.into(),
        embedded: 0,
        remaining: graph.count_nodes_missing_embedding().map_err(|e| e.to_string())?,
        dimension: stored,
        stopped_early: None,
    };
    if mode == ImportMode::DryRun {
        return Ok(report);
    }
    'run: while report.embedded < limit {
        let batch = graph
            .nodes_missing_embedding((limit - report.embedded).min(64))
            .map_err(|e| e.to_string())?;
        if batch.is_empty() {
            break;
        }
        for (id, label, content) in batch {
            let vector = match embed(crate::spectrum_graph::embedding_text(&label, &content)).await {
                Ok(vector) => vector,
                Err(error) => {
                    report.stopped_early = Some(format!(
                        "Embedding model unavailable ({error}). Pull it with: ollama pull {}",
                        crate::ollama_bridge::embed_model()
                    ));
                    break 'run;
                }
            };
            if vector.is_empty() || !vector.iter().all(|x| x.is_finite()) {
                report.stopped_early = Some("The embedding model returned an empty or non-finite vector".into());
                break 'run;
            }
            match report.dimension {
                Some(dimension) if dimension != vector.len() => {
                    report.stopped_early = Some(format!(
                        "This graph's vectors have {dimension} dimensions but the current embedding model returns {}. \
                         Mixing them would corrupt semantic search; switch PRISMOS_EMBED_MODEL back or re-embed the whole graph.",
                        vector.len()
                    ));
                    break 'run;
                }
                Some(_) => {}
                None => report.dimension = Some(vector.len()),
            }
            graph.set_node_embedding(&id, &vector).map_err(|e| e.to_string())?;
            report.embedded += 1;
        }
    }
    report.remaining = graph.count_nodes_missing_embedding().map_err(|e| e.to_string())?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_text(directory: &Path, name: &str, text: &str) -> PathBuf {
        let path = directory.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn folder_index_dry_run_counts_without_a_database() {
        let app = tempfile::tempdir().unwrap();
        let docs = tempfile::tempdir().unwrap();
        write_text(docs.path(), "notes/plan.md", "# Plan\nShip the receipts feature.");
        write_text(docs.path(), "data.csv", "a,b\n1,2\n");
        write_text(docs.path(), "photo.png", "not text");
        write_text(docs.path(), "node_modules/x.md", "ignored");
        let report = index_folder(app.path(), docs.path(), ImportMode::DryRun).unwrap();
        assert_eq!(report.files_found, 2, "png and node_modules must be ignored");
        assert_eq!(report.files_indexed, 0);
        assert!(!app.path().join("spectrum_graph.db").exists(), "dry run must not create a graph");
    }

    #[test]
    fn folder_index_is_idempotent_retrievable_and_retires_legacy_previews() {
        let app = tempfile::tempdir().unwrap();
        let docs = tempfile::tempdir().unwrap();
        let plan = write_text(docs.path(), "plan.md", "# Plan\nThe drift detector flags CVE-2025-31324 contradictions.");
        write_text(docs.path(), "big.md", &"x".repeat(1_048_577));
        let plan_path = plan.canonicalize().unwrap().display().to_string();
        // An older indexer stored this file as one 4 KB "Local file" preview node.
        let legacy_id = {
            let graph = SpectrumGraph::new(app.path()).unwrap();
            let content = format!("Local file: plan.md\nPath: {plan_path}\nSize: 10 bytes\n\n---\nold preview");
            let other = format!("Local file: plan.md\nPath: {plan_path}-other\nSize: 1 bytes\n\n---\nunrelated");
            graph.add_node("📄 plan.md (other)", &other, "document").unwrap();
            graph.add_node("📄 plan.md", &content, "document").unwrap().id
        };
        let first = index_folder(app.path(), docs.path(), ImportMode::Apply).unwrap();
        assert_eq!(first.files_found, 1, "files over 1 MB are not indexable");
        assert_eq!(first.files_indexed, 1);
        assert!(first.chunks >= 1);
        assert_eq!(first.legacy_previews_retired, 1, "only the exact Path: line may match");
        let graph = SpectrumGraph::new(app.path()).unwrap();
        assert_eq!(graph.peek_node(&legacy_id).unwrap().unwrap().node_type, "doc_chunk_retired");
        let hits = retrieve_passages(app.path(), "Which CVE does the drift detector flag?", 5).unwrap();
        assert!(hits.iter().any(|hit| hit.content.contains("CVE-2025-31324")));
        let nodes_before = graph.get_all_nodes().unwrap().len();
        let second = index_folder(app.path(), docs.path(), ImportMode::Apply).unwrap();
        assert_eq!(second.legacy_previews_retired, 0);
        assert_eq!(graph.get_all_nodes().unwrap().len(), nodes_before, "re-indexing must not duplicate nodes");
        let encoded = serde_json::to_string(&second).unwrap();
        assert!(!encoded.contains("drift detector"), "reports carry names and counts, never text");
    }

    #[tokio::test]
    async fn embedding_backfill_counts_fills_and_guards_dimensions() {
        let app = tempfile::tempdir().unwrap();
        assert!(embed_missing_with(app.path(), 10, ImportMode::Apply, |_| async { Ok(vec![1.0]) }).await.is_err(),
            "no graph, no run");
        {
            let graph = SpectrumGraph::new(app.path()).unwrap();
            for i in 0..5 {
                graph.add_node(&format!("Fact {i}"), "PrismOS keeps knowledge local", "learning").unwrap();
            }
            graph.add_node_with_layer("Try this", "suggested prompt", "suggestion", "ephemeral").unwrap();
        }
        let dry = embed_missing_with(app.path(), 100, ImportMode::DryRun, |_| async { panic!("dry run must not embed") }).await.unwrap();
        assert_eq!((dry.embedded, dry.remaining), (0, 5), "suggestions are never embedded");

        let mut seen = Vec::new();
        let partial = embed_missing_with(app.path(), 3, ImportMode::Apply, |text| {
            seen.push(text);
            async { Ok(vec![0.5, 0.25, 0.125]) }
        }).await.unwrap();
        assert_eq!((partial.embedded, partial.remaining, partial.dimension), (3, 2, Some(3)));
        assert!(seen.iter().all(|t| t.starts_with("Fact ") && t.contains("\nPrismOS keeps knowledge local")));

        let mismatch = embed_missing_with(app.path(), 10, ImportMode::Apply, |_| async { Ok(vec![1.0; 768]) }).await.unwrap();
        assert_eq!(mismatch.embedded, 0);
        assert!(mismatch.stopped_early.unwrap().contains("3 dimensions"));

        let down = embed_missing_with(app.path(), 10, ImportMode::Apply, |_| async { Err("connection refused".to_string()) }).await.unwrap();
        assert!(down.stopped_early.unwrap().contains("ollama pull"));
        assert_eq!(down.remaining, 2);

        let rest = embed_missing_with(app.path(), 10, ImportMode::Apply, |_| async { Ok(vec![0.1, 0.2, 0.3]) }).await.unwrap();
        assert_eq!((rest.embedded, rest.remaining, rest.stopped_early), (2, 0, None));
    }

    #[test]
    fn embedding_text_is_label_newline_content_capped_at_2000_chars() {
        assert_eq!(crate::spectrum_graph::embedding_text("L", "body"), "L\nbody");
        assert_eq!(crate::spectrum_graph::embedding_text("L", &"é".repeat(3000)).chars().count(), 2000);
    }

    fn write_pack(directory: &Path, documents: &[(&str, &str)]) {
        let entries: Vec<_> = documents.iter().map(|(file, text)| {
            fs::write(directory.join(file), text).unwrap();
            serde_json::json!({ "file": file, "reviewed": true, "sha256": format!("{:x}", Sha256::digest(text.as_bytes())) })
        }).collect();
        fs::write(
            directory.join("manifest.json"),
            serde_json::to_vec(&serde_json::json!({
                "format": FORMAT, "pack_id": "test-pack", "documents": entries,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn imported_pack_text_is_retrievable_and_missing_graphs_are_refused() {
        let app = tempfile::tempdir().unwrap();
        let pack = tempfile::tempdir().unwrap();
        write_pack(
            pack.path(),
            &[("sap-threats.md", "# SAP threats\nSAP Note 3594142 fixes CVE-2025-31324 in Visual Composer.")],
        );
        assert!(retrieve_passages(app.path(), "CVE-2025-31324", 5).is_err());
        import_pack(app.path(), pack.path(), ImportMode::Apply).unwrap();
        let hits = retrieve_passages(app.path(), "Which note fixes CVE-2025-31324?", 5).unwrap();
        assert!(!hits.is_empty());
        assert!(hits[0].label.contains("knowledge-pack://test-pack/sap-threats.md"));
        assert!(hits[0].content.contains("3594142"));
        assert!(retrieve_passages(app.path(), "pasta recipes", 5).unwrap().is_empty());
        // Many newer notes share the common words; the passage still leads both
        // the passage search and an ordinary chat turn.
        {
            let graph = SpectrumGraph::new(app.path()).unwrap();
            for i in 0..120 {
                graph.add_node(&format!("Note {i}"), "which note fixes the visual composer issue", "learning").unwrap();
            }
        }
        let hits = retrieve_passages(app.path(), "Which note fixes CVE-2025-31324?", 5).unwrap();
        assert!(hits[0].content.contains("3594142"));
        let chat = chat_context_labels(app.path(), "Which note fixes CVE-2025-31324?").unwrap();
        assert!(chat[0].contains("knowledge-pack://test-pack/sap-threats.md"), "got {:?}", chat.first());
        assert!(chat_context_labels(tempfile::tempdir().unwrap().path(), "anything").is_err());
    }

    #[test]
    fn dry_run_never_creates_or_modifies_a_database() {
        let app = tempfile::tempdir().unwrap();
        let pack = tempfile::tempdir().unwrap();
        write_pack(
            pack.path(),
            &[("grounding.md", "# Grounding\nUse cited evidence.")],
        );
        let report = import_pack(app.path(), pack.path(), ImportMode::DryRun).unwrap();
        assert_eq!(report.documents, 1);
        assert!(report.sources[0].chunk_ids.is_empty());
        assert_eq!(fs::read_dir(app.path()).unwrap().count(), 0);
        {
            let graph = SpectrumGraph::new(app.path()).unwrap();
            graph
                .add_node("Existing", "Existing user note", "note")
                .unwrap();
        }
        let before = fs::read(app.path().join("spectrum_graph.db")).unwrap();
        import_pack(app.path(), pack.path(), ImportMode::DryRun).unwrap();
        assert_eq!(
            before,
            fs::read(app.path().join("spectrum_graph.db")).unwrap()
        );
    }

    #[test]
    fn repeated_apply_keeps_ids_edges_and_user_notes() {
        let app = tempfile::tempdir().unwrap();
        let pack = tempfile::tempdir().unwrap();
        write_pack(
            pack.path(),
            &[(
                "reasoning.md",
                &"A sourced reasoning guideline. ".repeat(200),
            )],
        );
        let graph = SpectrumGraph::new(app.path()).unwrap();
        let user = graph
            .add_node("User note", "Keep this personal note.", "note")
            .unwrap();
        let first = import_pack(app.path(), pack.path(), ImportMode::Apply).unwrap();
        let before = graph.get_full_graph().unwrap();
        let second = import_pack(app.path(), pack.path(), ImportMode::Apply).unwrap();
        let after = graph.get_full_graph().unwrap();
        assert_eq!(first.sources[0].chunk_ids, second.sources[0].chunk_ids);
        assert_eq!(before.nodes.len(), after.nodes.len());
        assert_eq!(before.edges.len(), after.edges.len());
        assert!(after
            .nodes
            .iter()
            .any(|node| node.id == user.id && node.content == user.content));
        assert_eq!(
            first.sources[0].source,
            "knowledge-pack://test-pack/reasoning.md"
        );
        assert!(after
            .nodes
            .iter()
            .all(|node| !node.content.contains(&pack.path().display().to_string())));
    }

    #[test]
    fn invalid_later_document_prevents_all_writes() {
        let app = tempfile::tempdir().unwrap();
        let pack = tempfile::tempdir().unwrap();
        write_pack(
            pack.path(),
            &[
                ("first.md", "First reviewed source"),
                ("second.md", "Second reviewed source"),
            ],
        );
        fs::write(pack.path().join("second.md"), "Changed after review").unwrap();
        assert!(import_pack(app.path(), pack.path(), ImportMode::Apply)
            .unwrap_err()
            .contains("digest mismatch"));
        assert_eq!(fs::read_dir(app.path()).unwrap().count(), 0);
    }

    #[test]
    fn unlisted_or_unreviewed_markdown_is_rejected() {
        let app = tempfile::tempdir().unwrap();
        let pack = tempfile::tempdir().unwrap();
        write_pack(pack.path(), &[("first.md", "Reviewed source")]);
        fs::write(pack.path().join("unreviewed.md"), "Not reviewed").unwrap();
        assert!(import_pack(app.path(), pack.path(), ImportMode::DryRun)
            .unwrap_err()
            .contains("Unlisted"));
        let clean = tempfile::tempdir().unwrap();
        write_pack(clean.path(), &[("first.md", "Reviewed source")]);
        let manifest_path = clean.path().join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["documents"][0]["reviewed"] = false.into();
        fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(import_pack(app.path(), clean.path(), ImportMode::Apply)
            .unwrap_err()
            .contains("not marked reviewed"));
        assert_eq!(fs::read_dir(app.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_link_document_or_database_is_rejected() {
        let app = tempfile::tempdir().unwrap();
        let pack = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write_pack(pack.path(), &[("first.md", "Reviewed source")]);
        let linked = pack.path().join("alias.md");
        std::os::unix::fs::symlink(pack.path().join("first.md"), &linked).unwrap();
        assert!(import_pack(app.path(), pack.path(), ImportMode::Apply).is_err());
        let clean = tempfile::tempdir().unwrap();
        write_pack(clean.path(), &[("first.md", "Reviewed source")]);
        let external_db = outside.path().join("external.db");
        fs::write(&external_db, "do not touch").unwrap();
        std::os::unix::fs::symlink(&external_db, app.path().join("spectrum_graph.db")).unwrap();
        assert!(import_pack(app.path(), clean.path(), ImportMode::Apply)
            .unwrap_err()
            .contains("database target"));
        assert_eq!(fs::read_to_string(external_db).unwrap(), "do not touch");
    }
}
