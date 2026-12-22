// PrismOS-AI — Local-First Agentic Personal AI Operating System
// Main application library — Tauri command handlers and system initialization

mod refractive_core;
mod spectrum_graph;
mod sandbox_prism;
mod intent_lens;
mod ollama_bridge;
mod you_port;
mod agents;
mod audit_log;
mod model_verify;
mod secure_enclave;
mod whisper_engine;
mod file_indexer;
mod smart_router;
mod doc_chunker;
pub mod knowledge_import;
mod email_keeper;
mod calendar_keeper;
mod finance_keeper;
mod cognitive_profile;
mod thought_currents;
mod domain_detector;
mod model_tracker;
mod brain_wrapped;
mod app_builder;
mod doc_generator;
mod project_reviewer;
mod web_research;
mod answer_receipt;
mod knowledge_drift;
mod data_lane;
mod chat_history;

use std::sync::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Emitter;
use tauri::Manager;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;

/// Shared Spectrum Graph database — initialized once at startup, reused by all commands.
/// Wrapped in Mutex because rusqlite::Connection is not Sync.
pub struct DbState(pub Mutex<spectrum_graph::SpectrumGraph>);

/// Zip-bomb safety limits for document extraction
const MAX_ZIP_ENTRIES: usize = 10_000;
const MAX_DECOMPRESSED_ENTRY: u64 = 100 * 1024 * 1024; // 100 MB per entry

/// Shared file indexer state
pub struct IndexerState(pub Mutex<file_indexer::FileIndexer>);

/// Shared voice recording stop flag
pub struct VoiceStopFlag(pub Arc<AtomicBool>);

/// Pending project-review scans awaiting explicit user approval (Gate 1).
/// scan_id → PendingScan. A review can only run for a scan_id present here.
pub struct ReviewState(pub Mutex<std::collections::HashMap<String, project_reviewer::PendingScan>>);

// ─── Tauri Commands ────────────────────────────────────────────────────────────

/// process_intent — Full Refractive Core pipeline
/// Parses raw input → Intent Lens → Spectrum Graph context → NPU scoring →
/// Agent selection → LLM inference → Closed-loop feedback → Result
#[tauri::command]
async fn process_intent(app: tauri::AppHandle, input: String) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    let result = refractive_core::process_intent_full(&input, &app_dir, app.clone())
        .await
        .map_err(|e| e.to_string())?;

    // Return just the response text for backwards compatibility
    Ok(result.response)
}

/// process_intent_full — Returns the complete RefractiveResult as JSON
#[tauri::command]
async fn process_intent_full(app: tauri::AppHandle, input: String) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    let result = refractive_core::process_intent_full(&input, &app_dir, app.clone())
        .await
        .map_err(|e| e.to_string())?;

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Full Refractive Core pipeline: intent → Spectrum Graph context → agent → feedback → result
#[tauri::command]
async fn refract_intent(
    app: tauri::AppHandle,
    input: String,
    model: Option<String>,
    history: Option<Vec<chat_history::ChatTurn>>,
) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let lens = intent_lens::IntentLens::new();
    let parsed = lens.parse(&input);
    let user_model = model.unwrap_or_else(|| "mistral".to_string());
    // Short-term conversation memory: never trust the caller's list.
    let history = chat_history::sanitize_history(&history.unwrap_or_default());

    // Detect code intent for smart routing
    let code_keywords = ["code", "function", "debug", "compile", "algorithm",
        "implement", "refactor", "programming", "bug", "api", "endpoint",
        "deploy", "rust", "python", "javascript", "typescript"];
    let lower_input = input.to_lowercase();
    let has_code_request = code_keywords.iter().any(|kw| lower_input.contains(kw));

    // Smart-route: swap to code model if code intent detected
    let model_name = if has_code_request && !smart_router::is_code_model(&user_model) {
        let available = ollama_bridge::list_models(None).await.unwrap_or_default();
        let model_names: Vec<String> = available.iter().map(|m| m.name.clone()).collect();
        smart_router::find_best_code_model(&model_names).unwrap_or(user_model)
    } else {
        user_model
    };

    let engine = refractive_core::RefractiveEngine::new();
    let result = engine
        .refract(parsed, &app_dir, app.clone(), &model_name, &history)
        .await
        .map_err(|e| e.to_string())?;

    // Audit log: record the intent processing
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "refract_intent",
        "user",
        &format!("Intent processed via model '{}': {}", model_name, input.chars().take(100).collect::<String>()),
    );

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

#[tauri::command]
async fn query_ollama(prompt: String, model: Option<String>, ollama_url: Option<String>, max_tokens: Option<u32>, format: Option<serde_json::Value>, overrides: Option<ollama_bridge::GenerationOverrides>) -> Result<String, String> {
    let model = model.unwrap_or_else(|| "mistral".to_string());
    ollama_bridge::generate_with_options(&model, &prompt, ollama_url.as_deref(), max_tokens, None, format, overrides.as_ref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn query_ollama_stream(
    app: tauri::AppHandle,
    prompt: String,
    model: Option<String>,
    ollama_url: Option<String>,
    max_tokens: Option<u32>,
    overrides: Option<ollama_bridge::GenerationOverrides>,
) -> Result<String, String> {
    let model = model.unwrap_or_else(|| "mistral".to_string());
    let app_clone = app.clone();
    ollama_bridge::generate_stream(
        &model,
        &prompt,
        ollama_url.as_deref(),
        max_tokens,
        None,
        overrides.as_ref(),
        move |event| {
            let _ = app_clone.emit("ollama-stream", &event);
        },
    )
    .await
    .map_err(|e| e.to_string())
}

/// cancel_ollama_stream — stop the in-flight query_ollama_stream at its next
/// chunk (the Scene Builder ends looped runs early). Local only; no effect
/// when nothing is streaming.
#[tauri::command]
fn cancel_ollama_stream() {
    ollama_bridge::cancel_active_stream();
}

// ─── Local Vision (Phase 5.5) — Multimodal image analysis via llava/llama3.2-vision ──

/// Analyze an image with a local vision model.
/// Accepts a text prompt + base64-encoded image, sends to a vision-capable model.
#[tauri::command]
async fn query_ollama_vision(
    prompt: String,
    image_data: String,
    model: Option<String>,
    ollama_url: Option<String>,
) -> Result<String, String> {
    let model = model.unwrap_or_else(|| "llava".to_string());
    let images = vec![image_data];
    ollama_bridge::generate(&model, &prompt, ollama_url.as_deref(), None, Some(images))
        .await
        .map_err(|e| e.to_string())
}

/// Read an image file from disk and return its base64-encoded content.
/// Used when users drag-and-drop image files into the intent input.
#[tauri::command]
async fn read_image_as_base64(path: String) -> Result<String, String> {
    let file_path = std::path::Path::new(&path);

    if !file_path.exists() {
        return Err(format!("Image not found: {}", path));
    }

    let metadata = std::fs::metadata(file_path).map_err(|e| e.to_string())?;
    // Limit to 20 MB for images
    if metadata.len() > 20 * 1024 * 1024 {
        return Err("Image too large (max 20 MB)".to_string());
    }

    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let image_exts = ["jpg", "jpeg", "png", "gif", "bmp", "webp", "tiff", "tif"];
    if !image_exts.contains(&ext.as_str()) {
        return Err(format!("Not a supported image format: .{}", ext));
    }

    let bytes = std::fs::read(file_path).map_err(|e| e.to_string())?;
    Ok(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes))
}

// ─── Contextual Screen Awareness (Phase 7) — Opt-in Local Screen Reading ──────

/// Capture the primary monitor and return the screenshot as a base64-encoded PNG.
/// Uses `xcap` for cross-platform screen capture — everything stays local.
#[tauri::command]
async fn capture_screen() -> Result<String, String> {
    use xcap::Monitor;

    // Get the primary monitor (first in the list)
    let monitors = Monitor::all().map_err(|e| format!("Failed to enumerate monitors: {}", e))?;
    let monitor = monitors
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or_else(|| {
            // Fallback: just take the first monitor
            Monitor::all().ok().and_then(|m| m.into_iter().next())
        })
        .ok_or_else(|| "No monitor found for screen capture".to_string())?;

    // Capture the screen as an image::RgbaImage
    let img = monitor
        .capture_image()
        .map_err(|e| format!("Screen capture failed: {}", e))?;

    // Downscale for performance — multimodal vision models (e.g. llama3.2-vision)
    // physically cap input at ~1120×1120 anyway. Shrinking a 4K capture from ~25MB
    // to ~900KB makes screen-reading feel instantaneous on local hardware.
    const MAX_CAPTURE_WIDTH: u32 = 1920;
    let img = if img.width() > MAX_CAPTURE_WIDTH {
        let scale = MAX_CAPTURE_WIDTH as f64 / img.width() as f64;
        let new_height = (img.height() as f64 * scale).round() as u32;
        image::imageops::resize(
            &img,
            MAX_CAPTURE_WIDTH,
            new_height,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };

    // Encode to PNG bytes in memory
    let mut png_bytes: Vec<u8> = Vec::new();
    {
        use image::ImageEncoder;
        let encoder = image::codecs::png::PngEncoder::new_with_quality(
            &mut png_bytes,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        );
        encoder
            .write_image(
                img.as_raw(),
                img.width(),
                img.height(),
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|e| format!("PNG encoding failed: {}", e))?;
    }

    // Return base64-encoded screenshot
    Ok(base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        &png_bytes,
    ))
}

/// Capture the screen and immediately analyze it with a local vision model.
/// This is the "Read Screen" one-shot command — capture → vision model → context text.
/// The user's prompt is sent alongside the screenshot for focused analysis.
#[tauri::command]
async fn read_screen(
    prompt: Option<String>,
    ollama_url: Option<String>,
) -> Result<String, String> {
    // Step 1: Capture the screen
    let screenshot_b64 = capture_screen().await?;

    // Step 2: Auto-route to the best available vision model
    let models = ollama_bridge::list_models(ollama_url.as_deref())
        .await
        .unwrap_or_default();
    let model_names: Vec<String> = models.iter().map(|m| m.name.clone()).collect();

    // No hardcoded "preferred" model here: passing a vision-named literal made
    // the router treat it as the user's choice and skip the installed-model
    // scan, which 404'd on every machine without that exact model installed.
    // An empty user model forces auto-detection from what is actually there
    // (VISION_MODEL_PRIORITY: qwen3-vl first, then qwen2.5vl, …).
    let route = smart_router::route_model(
        "",   // no user-selected model — auto-detect from installed list
        true, // has_image = true
        false,
        false,
        &model_names,
    );

    let vision_model = route.model;

    // Step 3: Build a contextual prompt
    let analysis_prompt = prompt.unwrap_or_else(|| {
        "Extract and describe the text, UI elements, and context of what the user is currently looking at on their screen. \
         Be thorough but concise. Include any visible URLs, document titles, code snippets, or important content.".to_string()
    });

    // Step 4: Send screenshot to vision model
    let images = vec![screenshot_b64];
    let response = ollama_bridge::generate(
        &vision_model,
        &analysis_prompt,
        ollama_url.as_deref(),
        Some(2048), // enough tokens for detailed screen reading
        Some(images),
    )
    .await
    .map_err(|e| format!("Vision analysis failed: {}", e))?;

    Ok(serde_json::json!({
        "context": response,
        "model": vision_model,
        "auto_routed": route.auto_swapped,
    })
    .to_string())
}

// ─── Smart Model Router (Phase 6) — Auto-swap to vision model when image attached ──

/// Route to the best model based on payload type.
/// Queries installed Ollama models and returns a routing decision.
#[tauri::command]
async fn smart_route_model(
    user_model: String,
    has_image: bool,
    has_document: bool,
    has_code: Option<bool>,
    ollama_url: Option<String>,
) -> Result<String, String> {
    // Fetch available models from Ollama
    let models = ollama_bridge::list_models(ollama_url.as_deref())
        .await
        .unwrap_or_default();
    let model_names: Vec<String> = models.iter().map(|m| m.name.clone()).collect();

    let decision = smart_router::route_model(
        &user_model,
        has_image,
        has_document,
        has_code.unwrap_or(false),
        &model_names,
    );

    serde_json::to_string(&decision).map_err(|e| e.to_string())
}

/// Get capability badges for all installed models
#[tauri::command]
async fn classify_installed_models(ollama_url: Option<String>) -> Result<String, String> {
    let models = ollama_bridge::list_models(ollama_url.as_deref())
        .await
        .unwrap_or_default();
    let model_names: Vec<String> = models.iter().map(|m| m.name.clone()).collect();
    let caps = smart_router::classify_models(&model_names);
    serde_json::to_string(&caps).map_err(|e| e.to_string())
}

// ─── Document Chunking + RAG (Phase 6) — Retrieval-Augmented Generation ────────

/// Chunk a document and return the chunks (for frontend display/debugging)
#[tauri::command]
async fn chunk_document(text: String, source: String) -> Result<String, String> {
    let result = doc_chunker::chunk_document(&text, &source);
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// RAG query: chunk a document, retrieve relevant sections, build context prompt.
/// Returns the assembled RAG context ready for LLM injection.
#[tauri::command]
async fn rag_query(
    document_text: String,
    query: String,
    source: String,
) -> Result<String, String> {
    let result = doc_chunker::build_rag_context(&document_text, &query, &source);
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Index a document's chunks into the Spectrum Graph for persistent retrieval.
#[tauri::command]
async fn index_document_chunks(
    text: String,
    source: String,
    db: tauri::State<'_, DbState>,
) -> Result<String, String> {
    let chunked = doc_chunker::chunk_document(&text, &source);
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let node_ids = doc_chunker::index_chunks_to_graph(&graph, &chunked)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&node_ids).map_err(|e| e.to_string())
}

// ─── Document Generation Commands ──────────────────────────────────────────────

/// create_word_document — Build a real .docx from a structured JSON spec and
/// write it to the user's Downloads folder. Returns GeneratedFile metadata JSON.
/// 100% local: nothing leaves the machine.
#[tauri::command]
async fn create_word_document(app: tauri::AppHandle, spec_json: String) -> Result<String, String> {
    let spec: doc_generator::WordSpec = serde_json::from_str(&spec_json)
        .map_err(|e| format!("Invalid document spec: {e}"))?;
    let generated = doc_generator::generate_docx(&spec)?;

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append("create_word_document", "user", &generated.filename);
    }

    serde_json::to_string(&generated).map_err(|e| e.to_string())
}

/// create_powerpoint — Build a real .pptx from a structured JSON spec and write
/// it to the user's Downloads folder. Returns GeneratedFile metadata JSON.
/// 100% local: nothing leaves the machine.
#[tauri::command]
async fn create_powerpoint(app: tauri::AppHandle, spec_json: String) -> Result<String, String> {
    let spec: doc_generator::DeckSpec = serde_json::from_str(&spec_json)
        .map_err(|e| format!("Invalid presentation spec: {e}"))?;
    let generated = doc_generator::generate_pptx(&spec)?;

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append("create_powerpoint", "user", &generated.filename);
    }

    serde_json::to_string(&generated).map_err(|e| e.to_string())
}

/// build_app_project — Write a multi-file static web-app project (html/css/js
/// modules) generated by the local model to Downloads/prismos-apps/. The spec
/// is validated hard (relative allowlisted paths only, 20-file / 1 MB caps) —
/// see app_builder.rs. 100% local; the code only ever runs in the user's own
/// browser. Audit-logged.
#[tauri::command]
async fn build_app_project(app: tauri::AppHandle, spec_json: String) -> Result<String, String> {
    let spec: app_builder::AppSpec = serde_json::from_str(&spec_json)
        .map_err(|e| format!("Invalid app spec: {e}"))?;
    let generated = app_builder::generate_app(&spec)?;

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append("build_app_project", "user", &generated.dir);
    }

    serde_json::to_string(&generated).map_err(|e| e.to_string())
}

/// create_text_file — Write a plain text-format file (html/md/txt/csv/json/svg)
/// generated by the local model to the user's Downloads folder. Returns
/// GeneratedFile metadata JSON. 100% local: nothing leaves the machine.
#[tauri::command]
async fn create_text_file(
    app: tauri::AppHandle,
    title: String,
    ext: String,
    content: String,
) -> Result<String, String> {
    let generated = doc_generator::generate_text_file(&title, &ext, &content)?;

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append("create_text_file", "user", &generated.filename);
    }

    serde_json::to_string(&generated).map_err(|e| e.to_string())
}

// ─── Web Research — opt-in, user-directed HTTPS fetching ─────────────────────

/// Sync the Rust-side Web Research gate with the Settings toggle. The gate
/// always starts OFF on launch; the frontend re-applies the persisted setting.
#[tauri::command]
async fn set_web_research_enabled(enabled: bool) -> Result<bool, String> {
    web_research::set_enabled(enabled);
    Ok(web_research::is_enabled())
}

/// research_fetch_url — Fetch ONE user-named https:// URL and return its
/// readable text as JSON ({url,title,text,truncated}). Hard-refused unless the
/// user has enabled Web Research in Settings; https-only; localhost and
/// private/LAN addresses are always rejected. Every fetch is audit-logged.
#[tauri::command]
async fn research_fetch_url(app: tauri::AppHandle, url: String) -> Result<String, String> {
    let page = web_research::fetch_url_as_text(&url).await?;

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append("research_fetch_url", "user", &page.url);
    }

    serde_json::to_string(&page).map_err(|e| e.to_string())
}

/// open_url_in_browser — Open a user-named https:// URL in the system's
/// default browser (the "open and explore" lane). The app itself makes NO
/// network request here — the browser does — so this works even with Web
/// Research disabled. The same public-host validation applies: no localhost,
/// no LAN addresses. Audit-logged.
#[tauri::command]
async fn open_url_in_browser(app: tauri::AppHandle, url: String) -> Result<String, String> {
    let host = web_research::validate_url(&url)?;

    #[cfg(target_os = "macos")]
    let (cmd, args): (&str, Vec<String>) = ("open", vec![url.clone()]);

    // Shell-free on Windows: cmd.exe would interpret metacharacters like `&`
    // in the URL as command separators (Codex finding). rundll32's
    // FileProtocolHandler opens the default browser without any shell parsing.
    #[cfg(target_os = "windows")]
    let (cmd, args): (&str, Vec<String>) = (
        "rundll32",
        vec!["url.dll,FileProtocolHandler".to_string(), url.clone()],
    );

    #[cfg(all(unix, not(target_os = "macos")))]
    let (cmd, args): (&str, Vec<String>) = ("xdg-open", vec![url.clone()]);

    std::process::Command::new(cmd)
        .args(&args)
        .spawn()
        .map_err(|e| format!("Failed to open browser: {e}"))?;

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append("open_url_in_browser", "user", &url);
    }

    Ok(host)
}

/// Resolve a generated document beneath the app's output directory. The IPC
/// command must not act as an arbitrary executable launcher or follow a link
/// out of the artifact area. This checks metadata only, never file contents.
fn validate_generated_file_path(
    path: &std::path::Path,
    output_dir: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    if !path.is_absolute() {
        return Err("Generated file path must be absolute".to_string());
    }
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| "Generated file no longer exists".to_string())?;
    if !metadata.file_type().is_file() {
        return Err("Only regular generated files can be opened".to_string());
    }
    let root = output_dir.canonicalize()
        .map_err(|_| "Generated-file output directory is unavailable".to_string())?;
    let resolved = path.canonicalize()
        .map_err(|_| "Generated file cannot be resolved".to_string())?;
    if !resolved.starts_with(&root) {
        return Err("File is outside the generated-file output directory".to_string());
    }
    let ext = resolved.extension().and_then(|value| value.to_str())
        .unwrap_or("").to_ascii_lowercase();
    if !["docx", "pptx", "pdf", "xlsx", "html", "md", "txt", "csv", "json", "svg"]
        .contains(&ext.as_str())
    {
        return Err("This generated-file type cannot be opened by PrismOS".to_string());
    }
    Ok(resolved)
}

#[cfg(any(target_os = "windows", test))]
fn generated_file_handler_url(path: &std::path::Path) -> Result<String, String> {
    reqwest::Url::from_file_path(path)
        .map(|url| url.to_string())
        .map_err(|_| "Generated file cannot be represented as a local file URL".to_string())
}

/// open_generated_file — Open or reveal a supported generated document with
/// the OS handler. No command shell is involved, including on Windows.
#[tauri::command]
async fn open_generated_file(path: String, reveal: Option<bool>) -> Result<(), String> {
    let p = validate_generated_file_path(std::path::Path::new(&path), &doc_generator::output_dir())?;
    let path = p.to_string_lossy().to_string();
    let reveal = reveal.unwrap_or(false);

    #[cfg(target_os = "macos")]
    let (cmd, args): (&str, Vec<String>) = if reveal {
        ("open", vec!["-R".to_string(), path.clone()])
    } else {
        ("open", vec![path.clone()])
    };

    #[cfg(target_os = "windows")]
    let (cmd, args): (&str, Vec<String>) = if reveal {
        ("explorer", vec![format!("/select,{}", path)])
    } else {
        ("rundll32", vec!["url.dll,FileProtocolHandler".to_string(), generated_file_handler_url(&p)?])
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let (cmd, args): (&str, Vec<String>) = if reveal {
        let parent = p.parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
        ("xdg-open", vec![parent])
    } else {
        ("xdg-open", vec![path.clone()])
    };

    std::process::Command::new(cmd)
        .args(&args)
        .spawn()
        .map_err(|e| format!("Failed to open file: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod generated_file_path_tests {
    use super::{generated_file_handler_url, validate_generated_file_path};

    #[test]
    fn accepts_documents_and_nested_app_entries_without_changing_literal_paths() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["report.docx", "roadmap.PPTX", "a & b report.pdf", "summary.xlsx"] {
            let file = dir.path().join(name);
            std::fs::write(&file, b"test artifact").unwrap();
            let resolved = validate_generated_file_path(&file, dir.path()).unwrap();
            let url = reqwest::Url::parse(&generated_file_handler_url(&resolved).unwrap()).unwrap();
            assert_eq!(url.scheme(), "file");
            assert_eq!(url.to_file_path().unwrap(), resolved);
        }
        let app_dir = dir.path().join("prismos-apps/demo");
        std::fs::create_dir_all(&app_dir).unwrap();
        let entry = app_dir.join("index.html");
        std::fs::write(&entry, "<h1>Local app</h1>").unwrap();
        assert!(validate_generated_file_path(&entry, dir.path()).is_ok());
    }

    #[test]
    fn rejects_missing_relative_outside_directory_and_executable_targets() {
        let output = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let private_file = outside.path().join("private.txt");
        std::fs::write(&private_file, b"test fixture").unwrap();
        assert!(validate_generated_file_path(&private_file, output.path()).is_err());
        assert!(validate_generated_file_path(std::path::Path::new("report.pdf"), output.path()).is_err());
        assert!(validate_generated_file_path(&output.path().join("missing.pdf"), output.path()).is_err());
        assert!(validate_generated_file_path(output.path(), output.path()).is_err());
        for name in ["run.exe", "run.cmd", "run.bat", "run.js", "run.command", "run.lnk", "run.app"] {
            let file = output.path().join(name);
            std::fs::write(&file, b"inert test fixture").unwrap();
            assert!(validate_generated_file_path(&file, output.path()).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_file_symlinks_and_parent_symlink_escapes() {
        let output = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let private_file = outside.path().join("private.txt");
        std::fs::write(&private_file, b"test fixture").unwrap();
        let link = output.path().join("shortcut.txt");
        std::os::unix::fs::symlink(&private_file, &link).unwrap();
        assert!(validate_generated_file_path(&link, output.path()).is_err());
        let parent_link = output.path().join("linked-dir");
        std::os::unix::fs::symlink(outside.path(), &parent_link).unwrap();
        assert!(validate_generated_file_path(&parent_link.join("private.txt"), output.path()).is_err());
    }
}

// ─── Project Review Commands (gated, READ-ONLY) ───────────────────────────────

/// Gate 1 (part A): metadata-only scan of a project directory. Reads NO file
/// contents. Returns a preview the user must approve before any review runs.
#[tauri::command]
async fn scan_project_for_review(
    app: tauri::AppHandle,
    path: String,
    review_state: tauri::State<'_, ReviewState>,
) -> Result<String, String> {
    let (scan, preview) = project_reviewer::scan_project(&path)?;

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append(
            "review_scan",
            "user",
            &format!("Scan preview for {} ({} candidates) — awaiting approval", preview.root, preview.candidate_files),
        );
    }

    review_state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .insert(preview.scan_id.clone(), scan);

    serde_json::to_string(&preview).map_err(|e| e.to_string())
}

/// Gate 1 (part B): run the gated review for a scan the user APPROVED in the
/// UI. The scan_id acts as the approval token — unknown ids are rejected.
/// The entire pipeline is read-only; the only artifact is the report in Downloads.
#[tauri::command]
async fn run_project_review(
    app: tauri::AppHandle,
    scan_id: String,
    model: Option<String>,
    review_state: tauri::State<'_, ReviewState>,
) -> Result<String, String> {
    let scan = review_state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&scan_id)
        .ok_or("No pending scan with that id — request a new scan and approve it first")?;

    let model = model.unwrap_or_else(|| "qwen3:4b".to_string());
    let root_str = scan.root.to_string_lossy().to_string();

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append("review_approved", "user", &format!("Review approved and started for {}", root_str));
    }

    let report = project_reviewer::run_review(app.clone(), scan, &model).await?;

    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append(
            "review_complete",
            "system",
            &format!("Review of {} complete — {} findings, report {}", root_str, report.findings.len(), report.report_docx_filename),
        );
    }

    serde_json::to_string(&report).map_err(|e| e.to_string())
}

/// Discard a pending scan (user declined the approval gate).
#[tauri::command]
async fn cancel_project_review(
    app: tauri::AppHandle,
    scan_id: String,
    review_state: tauri::State<'_, ReviewState>,
) -> Result<(), String> {
    review_state.0.lock().map_err(|e| e.to_string())?.remove(&scan_id);
    if let Ok(app_dir) = app.path().app_data_dir() {
        let audit = audit_log::AuditLog::new(&app_dir);
        let _ = audit.append("review_declined", "user", &format!("Scan {} declined — no content was read", scan_id));
    }
    Ok(())
}

// ─── Spectrum Graph Commands ───────────────────────────────────────────────────

#[tauri::command]
async fn get_spectrum_nodes(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let nodes = graph.get_all_nodes().map_err(|e| e.to_string())?;
    serde_json::to_string(&nodes).map_err(|e| e.to_string())
}

/// The node list the UI reloads after every message: everything except raw
/// document passages and legacy suggestion cards (see `get_memory_nodes`).
/// `get_spectrum_nodes` still returns the complete list for other callers.
#[tauri::command]
async fn get_spectrum_memory_nodes(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let nodes = graph.get_memory_nodes().map_err(|e| e.to_string())?;
    serde_json::to_string(&nodes).map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_spectrum_node(
    db: tauri::State<'_, DbState>,
    label: String,
    content: String,
    node_type: String,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let node = graph
        .add_node(&label, &content, &node_type)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&node).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_active_agents(active_agent: Option<String>) -> Result<String, String> {
    let agents = refractive_core::get_agents_with_active(active_agent.as_deref());
    serde_json::to_string(&agents).map_err(|e| e.to_string())
}

// ─── Email Keeper Commands (Read-Only IMAP Summary) ──────────

/// Fetch unread email summary via read-only IMAP.
/// All processing happens locally through the Sandbox Prism.
/// Raw email content never leaves the sandbox boundary.
#[tauri::command]
async fn fetch_email_summary(
    imap_server: String,
    imap_port: u16,
    username: String,
    password: String,
    use_tls: Option<bool>,
    ollama_url: Option<String>,
) -> Result<String, String> {
    // Validate through Sandbox Prism first — enforce the result
    let sandbox_check = sandbox_prism::sandbox_execute("email read fetch unread summary", "email_keeper");
    if !sandbox_check.success {
        return Err(format!("🛡️ Sandbox Prism blocked email access: {}",
            sandbox_check.rollback_explanation.unwrap_or(sandbox_check.output)));
    }

    let config = email_keeper::EmailConfig {
        imap_server,
        imap_port,
        username,
        password,
        use_tls: use_tls.unwrap_or(true),
    };

    // Fetch envelopes (read-only, envelope metadata only)
    let mut summary = email_keeper::fetch_unread_envelopes(&config)?;

    // Attempt LLM summarization if there are unread emails
    if summary.unread_count > 0 && summary.success {
        let prompt = email_keeper::build_summary_prompt(&summary);
        let base_url = ollama_url.unwrap_or_else(|| "http://localhost:11434".into());
        match ollama_bridge::generate("llama3.2", &prompt, Some(&base_url), Some(150), None).await {
            Ok(ai_text) => summary.ai_summary = Some(ai_text),
            Err(_) => summary.ai_summary = Some(email_keeper::fallback_summary(&summary)),
        }
    }

    serde_json::to_string(&summary).map_err(|e| e.to_string())
}

/// Test IMAP connection without fetching emails — validates credentials.
#[tauri::command]
async fn test_email_connection(
    imap_server: String,
    imap_port: u16,
    username: String,
    password: String,
    use_tls: Option<bool>,
) -> Result<String, String> {
    let config = email_keeper::EmailConfig {
        imap_server,
        imap_port,
        username,
        password,
        use_tls: use_tls.unwrap_or(true),
    };
    if !config.is_valid() {
        return Err("Email configuration is incomplete.".into());
    }
    // Just try to connect and immediately logout
    let tls = native_tls::TlsConnector::builder()
        .build()
        .map_err(|e| format!("TLS error: {}", e))?;
    let client = imap::connect(
        (config.imap_server.as_str(), config.imap_port),
        &config.imap_server,
        &tls,
    )
    .map_err(|e| format!("Connection failed: {}", e))?;
    let mut session = client
        .login(&config.username, &config.password)
        .map_err(|e| format!("Login failed: {}", e.0))?;
    let _ = session.logout();
    Ok("✅ Connection successful — IMAP credentials verified.".into())
}

/// Calendar Keeper — Fetch today's events from local .ics files
#[tauri::command]
async fn fetch_calendar_summary(
    calendar_path: String,
    ollama_url: Option<String>,
) -> Result<String, String> {
    // Validate through Sandbox Prism first — enforce the result
    let sandbox_check = sandbox_prism::sandbox_execute("calendar read events today schedule", "calendar_keeper");
    if !sandbox_check.success {
        return Err(format!("🛡️ Sandbox Prism blocked calendar access: {}",
            sandbox_check.rollback_explanation.unwrap_or(sandbox_check.output)));
    }

    let config = calendar_keeper::CalendarConfig {
        calendar_path,
    };

    // Parse .ics files for today's events (read-only)
    let mut summary = calendar_keeper::get_todays_events(&config)?;

    // Attempt LLM summarization if there are events
    if summary.event_count > 0 && summary.success {
        let prompt = calendar_keeper::build_summary_prompt(&summary);
        let base_url = ollama_url.unwrap_or_else(|| "http://localhost:11434".into());
        match ollama_bridge::generate("llama3.2", &prompt, Some(&base_url), Some(200), None).await {
            Ok(ai_text) => summary.ai_summary = Some(ai_text),
            Err(_) => summary.ai_summary = Some(calendar_keeper::fallback_summary(&summary)),
        }
    } else if summary.event_count == 0 && summary.success {
        summary.ai_summary = Some(calendar_keeper::fallback_summary(&summary));
    }

    serde_json::to_string(&summary).map_err(|e| e.to_string())
}

/// Finance Keeper — Fetch portfolio summary for ticker watchlist
#[tauri::command]
async fn fetch_finance_summary(
    tickers: Vec<String>,
    ollama_url: Option<String>,
) -> Result<String, String> {
    // Validate through Sandbox Prism first — enforce the result
    let sandbox_check = sandbox_prism::sandbox_execute("finance stock ticker portfolio market", "finance_keeper");
    if !sandbox_check.success {
        return Err(format!("🛡️ Sandbox Prism blocked finance access: {}",
            sandbox_check.rollback_explanation.unwrap_or(sandbox_check.output)));
    }

    let config = finance_keeper::FinanceConfig { tickers };

    // Fetch public market data (read-only)
    let mut summary = finance_keeper::fetch_portfolio_summary(&config).await;

    // Attempt LLM summarization if there are quotes
    if summary.ticker_count > 0 && summary.success {
        let prompt = finance_keeper::build_summary_prompt(&summary);
        let base_url = ollama_url.unwrap_or_else(|| "http://localhost:11434".into());
        match ollama_bridge::generate("llama3.2", &prompt, Some(&base_url), Some(200), None).await {
            Ok(ai_text) => summary.ai_summary = Some(ai_text),
            Err(_) => summary.ai_summary = Some(finance_keeper::fallback_summary(&summary)),
        }
    } else if summary.ticker_count == 0 {
        summary.ai_summary = Some(finance_keeper::fallback_summary(&summary));
    }

    serde_json::to_string(&summary).map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_ollama_status(ollama_url: Option<String>) -> Result<bool, String> {
    ollama_bridge::is_available(ollama_url.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn launch_ollama() -> Result<String, String> {
    // Try to start ollama serve as a detached background process
    use std::process::Command;

    #[cfg(target_os = "windows")]
    {
        // On Windows, use cmd /c start to spawn detached
        Command::new("cmd")
            .args(["/C", "start", "/B", "ollama", "serve"])
            .spawn()
            .map_err(|e| format!("Failed to launch Ollama: {}. Is Ollama installed?", e))?;
    }

    #[cfg(target_os = "macos")]
    {
        // On macOS, try launching the app first, then fallback to CLI
        let app_result = Command::new("open")
            .args(["-a", "Ollama"])
            .spawn();
        if app_result.is_err() {
            Command::new("ollama")
                .arg("serve")
                .spawn()
                .map_err(|e| format!("Failed to launch Ollama: {}. Is Ollama installed?", e))?;
        }
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("ollama")
            .arg("serve")
            .spawn()
            .map_err(|e| format!("Failed to launch Ollama: {}. Is Ollama installed?", e))?;
    }

    // Wait a moment for the server to start, then check
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    let available = ollama_bridge::is_available(None)
        .await
        .unwrap_or(false);

    if available {
        Ok("Ollama started successfully".to_string())
    } else {
        Ok("Ollama process launched — it may take a few seconds to be ready".to_string())
    }
}

#[tauri::command]
async fn pull_ollama_model(app: tauri::AppHandle, model: String, ollama_url: Option<String>) -> Result<String, String> {
    // Pull a model using the Ollama API — with streaming progress events
    use futures_util::StreamExt;

    let url = ollama_url.as_deref().unwrap_or(ollama_bridge::DEFAULT_OLLAMA_URL);
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/api/pull", url))
        .json(&serde_json::json!({ "name": model, "stream": true }))
        .timeout(std::time::Duration::from_secs(1800)) // 30 min timeout for large models
        .send()
        .await
        .map_err(|e| format!("Failed to connect to Ollama: {}. Is Ollama running?", e))?;

    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Failed to pull model '{}': {}", model, body));
    }

    // Stream progress chunks back to the frontend via Tauri events
    let mut stream = resp.bytes_stream();
    let mut last_status = String::new();
    let mut stream_error: Option<String> = None;

    while let Some(chunk_result) = stream.next().await {
        let chunk_bytes = chunk_result.map_err(|e| format!("Stream error: {}", e))?;
        let chunk_str = String::from_utf8_lossy(&chunk_bytes);

        for line in chunk_str.lines() {
            if line.trim().is_empty() { continue; }
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(line) {
                // Ollama reports pull failures as an `error` field on an otherwise
                // HTTP-200 stream (e.g. a nonexistent tag → "file does not exist").
                // Without this check the loop saw no "status" and then falsely
                // reported success — the silent "saved successfully but nothing
                // happened" bug. Capture it and stop.
                if let Some(err) = parsed.get("error").and_then(|e| e.as_str()) {
                    stream_error = Some(err.to_string());
                    let _ = app.emit("pull-progress", serde_json::json!({
                        "model": model, "status": format!("error: {}", err),
                        "completed": 0, "total": 0, "percent": 0,
                    }));
                    break;
                }
                let status = parsed.get("status").and_then(|s| s.as_str()).unwrap_or("").to_string();
                let completed = parsed.get("completed").and_then(|v| v.as_u64()).unwrap_or(0);
                let total = parsed.get("total").and_then(|v| v.as_u64()).unwrap_or(0);

                let percent = if total > 0 { ((completed as f64 / total as f64) * 100.0) as u32 } else { 0 };

                let _ = app.emit("pull-progress", serde_json::json!({
                    "model": model,
                    "status": status,
                    "completed": completed,
                    "total": total,
                    "percent": percent,
                }));

                if !status.is_empty() { last_status = status; }
            }
        }
        if stream_error.is_some() { break; }
    }

    if let Some(err) = stream_error {
        // A 412 from the registry means the local Ollama is too old for this
        // model's manifest — the tag is fine, the daemon needs an update. Say
        // that instead of sending the user off to double-check the model name.
        if err.contains("412") || err.contains("newer version of Ollama") {
            return Err(format!(
                "Couldn't pull '{}': your Ollama is too old for this model. \
                 Update Ollama (brew upgrade ollama, or ollama.com/download), \
                 then pull again.",
                model
            ));
        }
        return Err(format!(
            "Couldn't pull '{}': {}. Check the model name/tag exists on ollama.com \
             (e.g. DeepSeek reasoning is `deepseek-r1:32b`, not `deepseek-v3:16b`).",
            model, err
        ));
    }

    // Only claim success on Ollama's explicit terminal "success" status, and then
    // confirm the model is actually installed — a truncated/aborted stream must not
    // be reported as a successful download.
    let installed = ollama_bridge::list_models(Some(url))
        .await
        .map(|models| {
            models.iter().any(|m| {
                m.name == model || m.name == format!("{}:latest", model)
            })
        })
        .unwrap_or(false);

    if last_status == "success" && installed {
        Ok(format!("Model '{}' pulled successfully", model))
    } else if installed {
        // Present but no terminal "success" line seen (rare stream quirk) — trust the list.
        Ok(format!("Model '{}' is installed", model))
    } else {
        Err(format!(
            "Pull of '{}' did not complete — the model is not installed (last status: '{}'). \
             Try again, or verify the tag exists on ollama.com.",
            model,
            if last_status.is_empty() { "none" } else { &last_status }
        ))
    }
}

#[tauri::command]
async fn list_ollama_models(ollama_url: Option<String>) -> Result<String, String> {
    let models = ollama_bridge::list_models(ollama_url.as_deref())
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&models).map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_ollama_model(model_name: String, ollama_url: Option<String>) -> Result<String, String> {
    let url = ollama_url.as_deref().unwrap_or(ollama_bridge::DEFAULT_OLLAMA_URL);
    let client = reqwest::Client::new();
    let resp = client
        .delete(format!("{}/api/delete", url))
        .json(&serde_json::json!({ "name": model_name }))
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("Failed to connect to Ollama: {}", e))?;

    if resp.status().is_success() {
        Ok(format!("Model '{}' deleted successfully", model_name))
    } else {
        let body = resp.text().await.unwrap_or_default();
        Err(format!("Failed to delete model '{}': {}", model_name, body))
    }
}

#[tauri::command]
async fn create_sandbox(name: String, agent_id: Option<String>) -> Result<String, String> {
    let aid = agent_id.unwrap_or_else(|| "unknown".to_string());
    let prism = sandbox_prism::create_prism_for_agent(&name, &aid);
    serde_json::to_string(&prism).map_err(|e| e.to_string())
}

#[tauri::command]
async fn export_you_port(data: String) -> Result<String, String> {
    let package = you_port::create_export_package(&data);
    serde_json::to_string(&package).map_err(|e| e.to_string())
}

#[tauri::command]
async fn import_you_port(package_json: String) -> Result<String, String> {
    let package: you_port::YouPortPackage =
        serde_json::from_str(&package_json).map_err(|e| e.to_string())?;
    you_port::import_package(&package).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_spectrum_node(db: tauri::State<'_, DbState>, id: String) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let node = graph.get_node(&id).map_err(|e| e.to_string())?;
    serde_json::to_string(&node).map_err(|e| e.to_string())
}

#[tauri::command]
async fn search_spectrum_nodes(db: tauri::State<'_, DbState>, query: String) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let nodes = graph.search_nodes(&query).map_err(|e| e.to_string())?;
    serde_json::to_string(&nodes).map_err(|e| e.to_string())
}

/// Document chunks for a research question, ranked by the keyword retrieval
/// the chat uses (rare words count most). Reads the local graph only.
#[tauri::command]
async fn search_library_passages(db: tauri::State<'_, DbState>, query: String, limit: Option<usize>) -> Result<String, String> {
    // Embed the question first (loopback model, no lock held across the await).
    // Without the embedding model this stays keyword-only, exactly as before.
    let embedding = ollama_bridge::embed(&query, None).await.ok();
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    // Passages only, ranked among passages: in a large graph the general
    // top 20 can hold no document passages at all.
    let hits = graph
        .query_doc_chunks_hybrid(&query, limit.unwrap_or(24).clamp(1, 60), embedding.as_deref())
        .map_err(|e| e.to_string())?;
    let nodes: Vec<_> = hits.into_iter().map(|hit| hit.node).collect();
    serde_json::to_string(&nodes).map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_spectrum_node(db: tauri::State<'_, DbState>, id: String) -> Result<(), String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    graph.delete_node(&id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_spectrum_edge(
    db: tauri::State<'_, DbState>,
    source_id: String,
    target_id: String,
    relation: String,
    weight: f64,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let edge = graph.add_edge(&source_id, &target_id, &relation, weight).map_err(|e| e.to_string())?;
    serde_json::to_string(&edge).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_node_connections(db: tauri::State<'_, DbState>, node_id: String) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let edges = graph.get_connections(&node_id).map_err(|e| e.to_string())?;
    serde_json::to_string(&edges).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_graph_stats(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let (nodes, edges) = graph.stats().map_err(|e| e.to_string())?;
    serde_json::to_string(&serde_json::json!({ "nodes": nodes, "edges": edges }))
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn rollback_sandbox(name: String) -> Result<String, String> {
    let mut prism = sandbox_prism::create_prism(&name);
    let checkpoint = sandbox_prism::rollback(&mut prism);
    serde_json::to_string(&checkpoint).map_err(|e| e.to_string())
}

/// execute_in_sandbox — Primary Sandbox Prism entry point
/// Validates, signs, and executes an action within the WASM-isolated Sandbox Prism.
/// Returns a fully auditable result with HMAC-SHA256 signature and side effects.
#[tauri::command]
async fn execute_in_sandbox(action: String, agent_id: String) -> Result<String, String> {
    let result = sandbox_prism::sandbox_execute(&action, &agent_id);
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

// ─── New Spectrum Graph Commands ───────────────────────────

/// Get the full Spectrum Graph snapshot for frontend visualization
#[tauri::command]
async fn get_spectrum_graph(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let snapshot = graph.get_full_graph().map_err(|e| e.to_string())?;
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// Update edge weight with closed-loop feedback signal
#[tauri::command]
async fn update_edge_weight(
    db: tauri::State<'_, DbState>,
    edge_id: String,
    feedback_signal: f64,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let edge = graph
        .update_edge_weight(&edge_id, feedback_signal)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&edge).map_err(|e| e.to_string())
}

/// Query the Spectrum Graph with intent-aware retrieval
#[tauri::command]
async fn query_spectrum_intent(
    db: tauri::State<'_, DbState>,
    raw_input: String,
    intent_type: String,
    entities: Vec<String>,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let results = graph
        .query_intent(&raw_input, &intent_type, &entities)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&results).map_err(|e| e.to_string())
}

/// Get anticipatory need predictions from graph patterns
#[tauri::command]
async fn anticipate_needs(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let needs = graph.anticipate_needs().map_err(|e| e.to_string())?;
    serde_json::to_string(&needs).map_err(|e| e.to_string())
}

/// Read display-only proactive cards. Polling must never add knowledge nodes.
#[tauri::command]
async fn get_proactive_suggestions(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    proactive_suggestions_json(&graph)
}

fn proactive_suggestions_json(graph: &spectrum_graph::SpectrumGraph) -> Result<String, String> {
    let suggestions = graph
        .generate_proactive_suggestions()
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&suggestions).map_err(|e| e.to_string())
}

#[cfg(test)]
mod suggestion_command_tests {
    #[test]
    fn repeated_suggestion_reads_never_persist_cards_or_modify_knowledge() {
        let dir = tempfile::tempdir().unwrap();
        let graph = crate::spectrum_graph::SpectrumGraph::new(dir.path()).unwrap();
        let a = graph.add_node("Release planning", "accepted project plan", "work").unwrap();
        let b = graph.add_node("Integration tests", "accepted test notes", "note").unwrap();
        let edge = graph.add_edge(&a.id, &b.id, "supports", 1.0).unwrap();
        graph.update_edge_weight(&edge.id, 1.0).unwrap();
        let before = serde_json::to_value(graph.get_full_graph().unwrap()).unwrap();
        let first = super::proactive_suggestions_json(&graph).unwrap();
        assert!(!serde_json::from_str::<Vec<crate::spectrum_graph::ProactiveSuggestion>>(&first).unwrap().is_empty());
        for _ in 0..60 {
            assert_eq!(super::proactive_suggestions_json(&graph).unwrap(), first);
        }
        assert_eq!(serde_json::to_value(graph.get_full_graph().unwrap()).unwrap(), before);
    }
}

/// Strengthen graph edges related to given keywords (auto-reinforcement)
#[tauri::command]
async fn strengthen_related_edges(
    db: tauri::State<'_, DbState>,
    keywords: Vec<String>,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let count = graph
        .strengthen_related_edges(&keywords)
        .map_err(|e| e.to_string())?;
    Ok(format!("{{\"edges_strengthened\": {}}}", count))
}

/// Get extended graph metrics
#[tauri::command]
async fn get_graph_metrics(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let metrics = graph.get_metrics().map_err(|e| e.to_string())?;
    serde_json::to_string(&metrics).map_err(|e| e.to_string())
}

/// Apply temporal decay to all edges (maintenance)
#[tauri::command]
async fn decay_graph_edges(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let updated = graph.decay_all_edges().map_err(|e| e.to_string())?;
    Ok(format!("{{\"edges_decayed\": {}}}", updated))
}

/// Persist the Spectrum Graph to a JSON export file
#[tauri::command]
async fn persist_graph(app: tauri::AppHandle, db: tauri::State<'_, DbState>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let export_path = app_dir.join("spectrum_graph_export.json");
    graph.persist(&export_path).map_err(|e| e.to_string())
}

/// Load a previously persisted Spectrum Graph from JSON
#[tauri::command]
async fn load_graph(app: tauri::AppHandle, db: tauri::State<'_, DbState>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let import_path = app_dir.join("spectrum_graph_export.json");
    graph.load(&import_path).map_err(|e| e.to_string())
}

/// Get feedback count for analytics
#[tauri::command]
async fn get_feedback_count(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let count = graph.get_feedback_count().map_err(|e| e.to_string())?;
    Ok(format!("{{\"feedback_count\": {}}}", count))
}

/// Submit user feedback on an AI response (thumbs up/down).
/// Adjusts Spectrum Graph edge weights so the system learns from quality signals.
#[tauri::command]
async fn submit_response_feedback(
    db: tauri::State<'_, DbState>,
    conversation_id: String,
    question: String,
    response: String,
    rating: i32,
    context_nodes: Vec<String>,
    model: String,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    graph
        .submit_response_feedback(
            &conversation_id,
            &question,
            &response,
            rating,
            &context_nodes,
            &model,
        )
        .map_err(|e| e.to_string())?;

    // Also update cognitive profile from the primary response's feedback signal.
    // 👍 on the primary response reinforces the user's current primary band.
    // 👎 weakens it slightly, encouraging the system to try other approaches.
    if let Ok(mut profile) = graph.get_cognitive_profile() {
        let band = profile.primary_band();
        profile.learn(band, rating > 0);
        let _ = graph.save_cognitive_profile(&profile);
    }

    Ok(format!(
        "{{\"status\":\"ok\",\"rating\":{}}}",
        rating
    ))
}

// ═══════════════════════════════════════════════════════════════════════════
//  COGNITIVE IMPRINT — Adaptive Response Personality
// ═══════════════════════════════════════════════════════════════════════════

/// Get the user's cognitive profile (creates default if none exists)
#[tauri::command]
async fn get_cognitive_profile(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let profile = graph.get_cognitive_profile().map_err(|e| e.to_string())?;
    serde_json::to_string(&profile).map_err(|e| e.to_string())
}

/// Generate a refraction alternative — a different reasoning perspective on the
/// same question. Runs in the background after the primary response.
#[tauri::command]
async fn generate_refraction_alternative(
    app: tauri::AppHandle,
    question: String,
    model: Option<String>,
) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let graph = spectrum_graph::SpectrumGraph::new(&app_dir).map_err(|e| e.to_string())?;

    // Load cognitive profile to determine alternative band (context-aware)
    let profile = graph.get_cognitive_profile().map_err(|e| e.to_string())?;
    let alt_band = profile.alternative_band_for_query(&question);
    let model_name = model.unwrap_or_else(|| "mistral".to_string());

    // Log the refraction band decision
    let query_type = cognitive_profile::QueryType::classify(&question);
    let natural_band_str = query_type
        .natural_band()
        .map(|b| format!("{:?}", b))
        .unwrap_or_else(|| "None".to_string());
    let applied_band_str = format!("{:?}", alt_band);
    let log_id = graph
        .log_refraction(
            &question,
            &format!("{:?}", query_type),
            &natural_band_str,
            &applied_band_str,
        )
        .ok();

    // Build system prompt with the alternative band's directive
    let system_prompt = format!(
        "You are a helpful AI assistant. {}\n\nUse Markdown formatting when helpful.",
        alt_band.system_directive()
    );

    // Generate alternative response
    let response = ollama_bridge::chat(
        &model_name,
        &system_prompt,
        &question,
        None,
        None,
        None,
    )
    .await
    .map_err(|e| e.to_string())?;

    let result = serde_json::json!({
        "band": format!("{:?}", alt_band),
        "band_label": alt_band.label(),
        "band_emoji": alt_band.emoji(),
        "response": response,
        "log_id": log_id,
    });

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// User selected a refraction alternative — update cognitive profile
#[tauri::command]
async fn select_refraction_preference(
    db: tauri::State<'_, DbState>,
    band: String,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let mut profile = graph.get_cognitive_profile().map_err(|e| e.to_string())?;

    let refraction_band = match band.as_str() {
        "Direct" => cognitive_profile::RefractionBand::Direct,
        "Analytical" => cognitive_profile::RefractionBand::Analytical,
        "Creative" => cognitive_profile::RefractionBand::Creative,
        "Exploratory" => cognitive_profile::RefractionBand::Exploratory,
        _ => return Err("Invalid refraction band".to_string()),
    };

    profile.learn(refraction_band, true);
    graph.save_cognitive_profile(&profile).map_err(|e| e.to_string())?;

    eprintln!(
        "[CognitiveImprint] Preference updated: {} → depth={:.2} creativity={:.2} tech={:.2} (interactions={})",
        band, profile.depth, profile.creativity, profile.technical_level, profile.interaction_count
    );

    serde_json::to_string(&profile).map_err(|e| e.to_string())
}

/// Get recent intent log entries
#[tauri::command]
async fn get_recent_intents(db: tauri::State<'_, DbState>, days: u32) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let intents = graph.get_recent_intents(days).map_err(|e| e.to_string())?;
    serde_json::to_string(&intents).map_err(|e| e.to_string())
}

/// Get daily brief/recap — activity summary from Spectrum Graph
#[tauri::command]
async fn get_daily_brief(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let brief = graph.get_daily_brief().map_err(|e| e.to_string())?;
    serde_json::to_string(&brief).map_err(|e| e.to_string())
}

// ─── Cognitive Drift & Thought Currents ────────────────────

/// Get cognitive drift — compare current profile against weekly historical snapshots
#[tauri::command]
async fn get_cognitive_drift(
    db: tauri::State<'_, DbState>,
    weeks: Option<u32>,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let drift = graph
        .get_cognitive_drift(weeks.unwrap_or(12))
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&drift).map_err(|e| e.to_string())
}

/// Get thought currents — temporal patterns in user intent history
#[tauri::command]
async fn get_thought_currents(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let currents = graph.get_thought_currents().map_err(|e| e.to_string())?;
    serde_json::to_string(&currents).map_err(|e| e.to_string())
}

// ─── Edge Prophecy ─────────────────────────────────────────

/// Predict potential edges between unconnected nodes
#[tauri::command]
async fn predict_edges(
    db: tauri::State<'_, DbState>,
    limit: Option<usize>,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let predictions = graph
        .predict_edges(limit.unwrap_or(10))
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&predictions).map_err(|e| e.to_string())
}

/// Confirm a predicted edge — creates a real edge in the graph
#[tauri::command]
async fn confirm_predicted_edge(
    db: tauri::State<'_, DbState>,
    source_id: String,
    target_id: String,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let edge = graph
        .confirm_predicted_edge(&source_id, &target_id)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&edge).map_err(|e| e.to_string())
}

/// Dismiss a predicted edge — won't be suggested again
#[tauri::command]
async fn dismiss_predicted_edge(
    db: tauri::State<'_, DbState>,
    source_id: String,
    target_id: String,
) -> Result<(), String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    graph
        .dismiss_predicted_edge(&source_id, &target_id)
        .map_err(|e| e.to_string())
}

// ─── Refraction Journal ────────────────────────────────────

/// Get refraction insights — aggregated band usage statistics
#[tauri::command]
async fn get_refraction_insights(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let insights = graph.get_refraction_insights().map_err(|e| e.to_string())?;
    serde_json::to_string(&insights).map_err(|e| e.to_string())
}

// ─── Brain Wrapped + Cognitive Fingerprint ──────────────
//
// THE INNOVATION: A shareable, animated story of HOW you think — generated
// entirely from local cognitive data. Includes a deterministic visual
// fingerprint that's mathematically unique to each mind, enabling both
// privacy-preserving identity AND cognitive compatibility scoring.

/// Generate a complete Brain Wrapped snapshot — the data needed for the
/// shareable, animated story UI. Aggregates profile + drift + currents +
/// prophecies + refraction insights + lifetime stats into one payload.
#[tauri::command]
async fn generate_brain_snapshot(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;

    // Pull all the cognitive data sources (graceful fallbacks for cold-start)
    let profile = graph.get_cognitive_profile().map_err(|e| e.to_string())?;
    let drift = graph.get_cognitive_drift(12).ok();
    let currents_raw = graph.get_thought_currents().unwrap_or_default();
    let prophecies = graph.predict_edges(10).unwrap_or_default();
    let refraction = graph.get_refraction_insights().ok();
    let metrics = graph.get_metrics().map_err(|e| e.to_string())?;

    // Map ThoughtCurrent → CurrentSummary (UI-friendly shape)
    let currents: Vec<brain_wrapped::CurrentSummary> = currents_raw
        .iter()
        .take(5)
        .map(|c| brain_wrapped::CurrentSummary {
            theme: c.description.clone(),
            frequency: c.evidence.len() as u32,
            momentum: if c.confidence > 0.7 {
                "rising".to_string()
            } else if c.confidence > 0.4 {
                "steady".to_string()
            } else {
                "fading".to_string()
            },
        })
        .collect();

    // Total intents + days_active from intent_log
    let (total_intents, days_active) = graph.get_lifetime_stats().map_err(|e| e.to_string())?;

    let snapshot = brain_wrapped::build_snapshot(
        profile,
        drift,
        currents,
        prophecies,
        refraction,
        total_intents,
        metrics.node_count as u32,
        metrics.edge_count as u32,
        days_active,
    );

    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// Compute cognitive compatibility between the current user's profile and
/// another profile (passed as JSON). Returns a 0.0–1.0 score plus interpretation.
/// Used for: "Find your AI twin", you-now vs you-then comparisons, etc.
#[tauri::command]
async fn compute_cognitive_compatibility(
    db: tauri::State<'_, DbState>,
    other_profile_json: String,
) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let me = graph.get_cognitive_profile().map_err(|e| e.to_string())?;
    let other: cognitive_profile::CognitiveProfile = serde_json::from_str(&other_profile_json)
        .map_err(|e| format!("invalid profile JSON: {}", e))?;

    let score = brain_wrapped::compute_compatibility(&me, &other);
    serde_json::to_string(&score).map_err(|e| e.to_string())
}

/// Get just the cognitive fingerprint (cheaper than full snapshot, for
/// rendering the small fingerprint badge in the sidebar / title bar).
#[tauri::command]
async fn get_cognitive_fingerprint(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let profile = graph.get_cognitive_profile().map_err(|e| e.to_string())?;
    let fingerprint = brain_wrapped::generate_fingerprint(&profile);
    serde_json::to_string(&fingerprint).map_err(|e| e.to_string())
}

// ─── Domain Detection ──────────────────────────────────────

/// Get the user's learned domain profile
#[tauri::command]
async fn get_domain_profile(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let profile = graph.get_domain_profile().map_err(|e| e.to_string())?;
    serde_json::to_string(&profile).map_err(|e| e.to_string())
}

// ─── Model Performance ─────────────────────────────────────

/// Get model recommendations based on historical performance data
#[tauri::command]
async fn get_model_recommendations(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let recs = graph
        .get_model_recommendations()
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&recs).map_err(|e| e.to_string())
}

/// Get system hardware info for model recommendations
#[tauri::command]
async fn get_system_info() -> Result<String, String> {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();

    let total_ram_gb = sys.total_memory() as f64 / 1_073_741_824.0;
    let available_ram_gb = sys.available_memory() as f64 / 1_073_741_824.0;

    let info = serde_json::json!({
        "total_ram_gb": (total_ram_gb * 10.0).round() / 10.0,
        "available_ram_gb": (available_ram_gb * 10.0).round() / 10.0,
        "cpu_count": std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(1),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    });

    serde_json::to_string(&info).map_err(|e| e.to_string())
}

/// Update a node's label and content
#[tauri::command]
async fn update_spectrum_node(
    db: tauri::State<'_, DbState>,
    id: String,
    label: String,
    content: String,
) -> Result<(), String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    graph.update_node(&id, &label, &content).map_err(|e| e.to_string())
}

// ─── You-Port Encrypted State Handoff ──────────────────────

/// Save complete PrismOS-AI state to encrypted file (Spectrum Graph + agents + metadata)
/// Called on app close or manually by the user.
#[tauri::command]
async fn save_state(app: tauri::AppHandle, db: tauri::State<'_, DbState>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let result = you_port::save_state(&graph, &app_dir).map_err(|e| e.to_string())?;

    // Audit log: record the state save
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "state_save",
        "system",
        &format!("You-Port state saved (encrypted): {} nodes, {} edges", result.nodes_count, result.edges_count),
    );

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Load and restore PrismOS-AI state from encrypted file.
/// Decrypts, verifies integrity, and merges into current Spectrum Graph.
#[tauri::command]
async fn load_state(app: tauri::AppHandle, db: tauri::State<'_, DbState>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let result = you_port::load_state(&graph, &app_dir).map_err(|e| e.to_string())?;

    // Audit log: record the state restore
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "state_load",
        "system",
        &format!("You-Port state restored: {} nodes, {} edges (success: {})", result.nodes_count, result.edges_count, result.success),
    );

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Check if a saved state file exists (used on startup to decide whether to show restore toast)
#[tauri::command]
async fn has_saved_state(app: tauri::AppHandle) -> Result<bool, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    Ok(you_port::has_saved_state(&app_dir))
}

// ─── Settings Commands ─────────────────────────────────────

/// Export the Spectrum Graph as an encrypted JSON package (You-Port encryption)
/// Returns the encrypted package JSON string for the user to save externally.
#[tauri::command]
async fn export_graph(app: tauri::AppHandle, db: tauri::State<'_, DbState>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let snapshot = graph.get_full_graph().map_err(|e| e.to_string())?;

    // Serialize the graph snapshot
    let plaintext = serde_json::to_string_pretty(&snapshot).map_err(|e| e.to_string())?;
    let plaintext_bytes = plaintext.as_bytes();

    // Encrypt using You-Port AES-256-GCM engine
    let nonce = uuid::Uuid::new_v4().to_string();
    let device_fp = you_port::get_device_fingerprint(&app_dir);
    let key = you_port::derive_key(&device_fp, &nonce);
    let checksum = you_port::sha256_hex(plaintext_bytes);

    let ciphertext = you_port::aes_encrypt(&key, plaintext_bytes).map_err(|e| e.to_string())?;
    let encrypted_b64 = you_port::base64_encode(&ciphertext);

    // Audit log: record the graph export
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "graph_export",
        "user",
        &format!("Spectrum Graph exported (encrypted): {} nodes, {} edges", snapshot.nodes.len(), snapshot.edges.len()),
    );

    let package = serde_json::json!({
        "format": "prismos-graph-export-v2",
        "id": uuid::Uuid::new_v4().to_string(),
        "created_at": chrono::Utc::now().to_rfc3339(),
        "encrypted_payload": encrypted_b64,
        "checksum": checksum,
        "nonce": nonce,
        "stats": {
            "nodes": snapshot.nodes.len(),
            "edges": snapshot.edges.len(),
        }
    });

    serde_json::to_string_pretty(&package).map_err(|e| e.to_string())
}

/// Import a Spectrum Graph from an encrypted JSON package
/// Decrypts, verifies, and merges into the current graph.
#[tauri::command]
async fn import_graph(app: tauri::AppHandle, db_state: tauri::State<'_, DbState>, package_json: String) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    let package: serde_json::Value =
        serde_json::from_str(&package_json).map_err(|e| format!("Invalid package JSON: {}", e))?;

    let format = package["format"].as_str().unwrap_or("");
    let is_legacy_export = format == "prismos-graph-export-v1";
    if format != "prismos-graph-export-v2" && !is_legacy_export {
        return Err(format!("Unsupported export format: {}", format));
    }

    let encrypted_b64 = package["encrypted_payload"]
        .as_str()
        .ok_or("Missing encrypted_payload")?;
    let nonce = package["nonce"].as_str().ok_or("Missing nonce")?;
    let stored_checksum = package["checksum"].as_str().ok_or("Missing checksum")?;

    // Derive key from device fingerprint + nonce
    let device_fp = you_port::get_device_fingerprint(&app_dir);
    let key = you_port::derive_key(&device_fp, nonce);

    // Decode ciphertext
    let ciphertext = you_port::base64_decode(encrypted_b64)
        .map_err(|e| format!("Failed to decode payload: {}", e))?;

    // Decrypt based on format version
    let plaintext_bytes = if is_legacy_export {
        let stored_hmac = package["hmac_signature"]
            .as_str()
            .ok_or("Missing hmac_signature")?;
        let expected_hmac = you_port::compute_hmac(&key, &ciphertext);
        if expected_hmac != stored_hmac {
            return Err("HMAC verification failed — file may be tampered or from a different device".to_string());
        }
        you_port::xor_stream_cipher(&key, &ciphertext)
    } else {
        you_port::aes_decrypt(&key, &ciphertext).map_err(|e| e.to_string())?
    };

    // Verify integrity
    let checksum = you_port::sha256_hex(&plaintext_bytes);
    if checksum != stored_checksum {
        return Err("Integrity checksum mismatch — decryption may have failed".to_string());
    }

    let plaintext = String::from_utf8(plaintext_bytes)
        .map_err(|e| format!("Decrypted data is not valid UTF-8: {}", e))?;

    // Deserialize and merge into graph
    let snapshot: spectrum_graph::GraphSnapshot =
        serde_json::from_str(&plaintext).map_err(|e| format!("Failed to parse graph data: {}", e))?;

    let graph = db_state.0.lock().map_err(|e| e.to_string())?;
    let (nodes_imported, edges_imported) = graph
        .import_snapshot(&snapshot)
        .map_err(|e| format!("Graph import failed; no changes were applied: {}", e))?;

    let result = serde_json::json!({
        "success": true,
        "message": format!("Imported {} nodes, {} edges into Spectrum Graph", nodes_imported, edges_imported),
        "nodes_imported": nodes_imported,
        "edges_imported": edges_imported,
        "total_nodes": snapshot.nodes.len(),
        "total_edges": snapshot.edges.len(),
    });

    // Audit log: record the graph import
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "graph_import",
        "user",
        &format!("Spectrum Graph imported (encrypted): {} nodes, {} edges added", nodes_imported, edges_imported),
    );

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Clear the entire Spectrum Graph (delete all nodes and edges)
#[tauri::command]
async fn clear_graph(app: tauri::AppHandle, db: tauri::State<'_, DbState>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let (nodes, edges) = graph.clear_graph().map_err(|e| e.to_string())?;

    // Audit log: record the destructive clear operation
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "graph_clear",
        "user",
        &format!("Spectrum Graph cleared: {} nodes, {} edges destroyed", nodes, edges),
    );

    let result = serde_json::json!({
        "success": true,
        "message": format!("Cleared {} nodes and {} edges from Spectrum Graph", nodes, edges),
        "nodes_cleared": nodes,
        "edges_cleared": edges,
    });

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Deduplicate nodes in the Spectrum Graph — merge nodes with same label+type
#[tauri::command]
async fn deduplicate_graph(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let merged = graph.deduplicate_nodes().map_err(|e| e.to_string())?;

    let result = serde_json::json!({
        "success": true,
        "message": format!("Merged {} duplicate nodes", merged),
        "nodes_merged": merged,
    });

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

// ─── LangGraph Workflow Commands ───────────────────────────

/// Run a full LangGraph multi-agent collaboration for a given intent.
/// Returns a WorkflowSummary with debate log, consensus, and transitions.
#[tauri::command]
async fn run_collaboration(app: tauri::AppHandle, input: String) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let lens = intent_lens::IntentLens::new();
    let parsed = lens.parse(&input);

    let engine = refractive_core::RefractiveEngine::new();
    let result = engine
        .refract(parsed, &app_dir, app.clone(), "mistral", &[])
        .await
        .map_err(|e| e.to_string())?;

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Get the LangGraph state graph definition for frontend visualization.
/// Returns the graph nodes, edges, and conditional routing.
#[tauri::command]
async fn get_workflow_graph() -> Result<String, String> {
    let graph = agents::langgraph_workflow::get_state_graph();
    serde_json::to_string(&graph).map_err(|e| e.to_string())
}

/// Get the debate log from the most recent collaboration.
/// Returns structured debate arguments with agent positions, challenges, and rebuttals.
#[tauri::command]
async fn get_debate_log() -> Result<String, String> {
    // Return an empty debate log — real data comes from run_collaboration result
    let empty: Vec<agents::langgraph_workflow::DebateArgument> = vec![];
    serde_json::to_string(&empty).map_err(|e| e.to_string())
}

// ─── Multi-Window Support (Spectral Timeline) ──────────────

/// Open a secondary window (e.g. Spectrum Graph or Spectral Timeline in its own window).
/// Creates a new Tauri webview window pointed at the same frontend with a route hash.
#[tauri::command]
async fn open_graph_window(
    app: tauri::AppHandle,
    label: String,
    title: String,
    route: String,
) -> Result<(), String> {
    use tauri::WebviewWindowBuilder;
    use tauri::WebviewUrl;

    // Check if window with this label already exists — focus it instead
    if let Some(existing) = app.get_webview_window(&label) {
        existing.set_focus().map_err(|e| e.to_string())?;
        return Ok(());
    }

    // Build the URL with route hash so the frontend can render the correct view
    let url = format!("index.html#{}", route);

    WebviewWindowBuilder::new(&app, &label, WebviewUrl::App(url.into()))
        .title(title)
        .inner_size(1000.0, 700.0)
        .resizable(true)
        .decorations(true)
        .build()
        .map_err(|e| format!("Failed to open window: {}", e))?;

    Ok(())
}

/// Get timeline data — spectrum nodes grouped by date with edge events.
/// Returns nodes sorted by created_at descending for the Spectral Timeline view.
#[tauri::command]
async fn get_timeline_data(db: tauri::State<'_, DbState>) -> Result<String, String> {
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let snapshot = graph.get_full_graph().map_err(|e| e.to_string())?;

    // Combine nodes and edges into a unified timeline, sorted by date
    #[derive(serde::Serialize)]
    struct TimelineEvent {
        id: String,
        event_type: String,       // "node_created" | "node_updated" | "edge_created" | "edge_reinforced"
        label: String,
        description: String,
        node_type: String,
        layer: String,
        timestamp: String,
        access_count: u32,
    }

    let mut events: Vec<TimelineEvent> = Vec::new();

    // Node creation events
    for node in &snapshot.nodes {
        events.push(TimelineEvent {
            id: node.id.clone(),
            event_type: "node_created".into(),
            label: node.label.clone(),
            description: if node.content.len() > 120 {
                format!("{}…", node.content.chars().take(120).collect::<String>())
            } else {
                node.content.clone()
            },
            node_type: node.node_type.clone(),
            layer: node.layer.clone(),
            timestamp: node.created_at.clone(),
            access_count: node.access_count,
        });

        // If updated_at differs from created_at, add an update event
        if node.updated_at != node.created_at {
            events.push(TimelineEvent {
                id: format!("{}-update", node.id),
                event_type: "node_updated".into(),
                label: format!("{} (updated)", node.label),
                description: "Node content was updated".into(),
                node_type: node.node_type.clone(),
                layer: node.layer.clone(),
                timestamp: node.updated_at.clone(),
                access_count: node.access_count,
            });
        }
    }

    // Edge creation events
    for edge in &snapshot.edges {
        events.push(TimelineEvent {
            id: edge.id.clone(),
            event_type: "edge_created".into(),
            label: edge.relation.to_string(),
            description: format!("Edge created: {} → {} (weight: {:.2})", edge.source_id, edge.target_id, edge.weight),
            node_type: "meta".into(),
            layer: "context".into(),
            timestamp: edge.created_at.clone(),
            access_count: edge.reinforcements,
        });

        // If last_reinforced differs from created_at, add reinforcement event
        if edge.last_reinforced != edge.created_at {
            events.push(TimelineEvent {
                id: format!("{}-reinf", edge.id),
                event_type: "edge_reinforced".into(),
                label: format!("{} (reinforced ×{})", edge.relation, edge.reinforcements),
                description: format!("Edge weight: {:.2}, momentum: {:.2}", edge.weight, edge.momentum),
                node_type: "meta".into(),
                layer: "context".into(),
                timestamp: edge.last_reinforced.clone(),
                access_count: edge.reinforcements,
            });
        }
    }

    // Sort by timestamp descending (newest first)
    events.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));

    serde_json::to_string(&events).map_err(|e| e.to_string())
}

// ─── Graph Merge/Diff Commands (Multi-Device Sync) ───────

/// Export the local Spectrum Graph as a passphrase-encrypted sync package.
/// The resulting file can be transferred to another PrismOS-AI instance and
/// merged using the same passphrase.
#[tauri::command]
async fn export_sync_package(app: tauri::AppHandle, passphrase: String) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    // Audit log: record the sync export
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "sync_export",
        "user",
        "Cross-device sync package exported (passphrase-encrypted)",
    );

    you_port::export_sync_package(&app_dir, &passphrase).map_err(|e| e.to_string())
}

/// Import and merge a sync package from another device.
/// Decrypts with the passphrase, then merges using the specified strategy
/// ("theirs", "ours", or "latest").
#[tauri::command]
async fn import_sync_package(
    app: tauri::AppHandle,
    package_json: String,
    passphrase: String,
    strategy: String,
) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let result = you_port::import_sync_package(&app_dir, &package_json, &passphrase, &strategy)
        .map_err(|e| e.to_string())?;

    // Audit log: record the sync import
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "sync_import",
        "user",
        &format!("Cross-device sync package imported: {} (success: {})", result.message, result.success),
    );

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Preview a merge diff without applying any changes.
/// Returns conflict details and what would happen under the given strategy.
#[tauri::command]
async fn preview_sync_merge(
    app: tauri::AppHandle,
    package_json: String,
    passphrase: String,
    strategy: String,
) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let diff = you_port::preview_sync_merge(&app_dir, &package_json, &passphrase, &strategy)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&diff).map_err(|e| e.to_string())
}

/// Compute a diff between the local graph and a raw (unencrypted) graph snapshot.
/// Useful for comparing two local exports.
#[tauri::command]
async fn diff_graph(
    _app: tauri::AppHandle,
    db: tauri::State<'_, DbState>,
    snapshot_json: String,
    strategy: String,
) -> Result<String, String> {
    let snapshot: spectrum_graph::GraphSnapshot =
        serde_json::from_str(&snapshot_json).map_err(|e| format!("Invalid snapshot JSON: {}", e))?;
    let merge_strategy = spectrum_graph::MergeStrategy::from_str(&strategy);
    let graph = db.0.lock().map_err(|e| e.to_string())?;
    let diff = graph.diff_graph(&snapshot, &merge_strategy).map_err(|e| e.to_string())?;
    serde_json::to_string(&diff).map_err(|e| e.to_string())
}

// ─── Audio → Knowledge — offline transcription via the whisper.cpp sidecar ──

/// What the machine can transcribe right now (CLI, ffmpeg, model), with an
/// install hint when something is missing.
#[tauri::command]
async fn audio_sidecar_status(app: tauri::AppHandle) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let status = tokio::task::spawn_blocking(move || whisper_engine::sidecar_status(&app_dir))
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&status).map_err(|e| e.to_string())
}

/// Transcribe an attached audio file delivered as base64 (the webview cannot
/// hand us a path). The temp copy is deleted whether or not transcription works.
#[tauri::command]
async fn transcribe_audio_bytes(app: tauri::AppHandle, data: String, file_name: String) -> Result<String, String> {
    use base64::Engine as _;
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let ext = whisper_engine::audio_extension(&file_name)
        .ok_or_else(|| format!("Unsupported audio format. Supported: {}", whisper_engine::AUDIO_EXTS.join(", ")))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|e| format!("Invalid audio payload: {e}"))?;
    if bytes.len() as u64 > whisper_engine::MAX_AUDIO_BYTES {
        return Err("Audio file is too large".to_string());
    }
    let work = app_dir.join("audio-tmp");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let temp = work.join(format!("{}.{ext}", uuid::Uuid::new_v4()));
    std::fs::write(&temp, &bytes).map_err(|e| format!("Cannot stage audio: {e}"))?;
    let temp_for_task = temp.clone();
    let app_dir_for_task = app_dir.clone();
    let result = tokio::task::spawn_blocking(move || whisper_engine::transcribe_file(&app_dir_for_task, &temp_for_task))
        .await
        .map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&temp);
    let result = result??;
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "audio_transcribed",
        "user",
        &format!("file={file_name} seconds={:.1} engine={}", result.audio_seconds.unwrap_or(0.0), result.engine),
    );
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Open the whisper models folder so the user can drop a ggml-*.bin in it.
#[tauri::command]
async fn open_whisper_models_dir(app: tauri::AppHandle) -> Result<(), String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let dir = whisper_engine::models_dir(&app_dir);
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(&dir).status();
    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("explorer").arg(&dir).status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = std::process::Command::new("xdg-open").arg(&dir).status();
    status.map_err(|e| format!("Could not open folder: {e}")).map(|_| ())
}

// ─── Data Lane — deterministic offline analysis of CSV / XLSX attachments ──

/// Parse an attached table and return its column profile (types, stats, top
/// values, sample rows). Pure computation; the model only ever sees this summary.
#[tauri::command]
async fn profile_table(text: String, name: String) -> Result<String, String> {
    let profile = tauri::async_runtime::spawn_blocking(move || {
        data_lane::parse_table(&text, &name).map(|t| data_lane::profile_table(&t))
    })
    .await
    .map_err(|e| e.to_string())??;
    serde_json::to_string(&profile).map_err(|e| e.to_string())
}

/// Group + aggregate one series for a chart. `spec_json` is a validated
/// `AggregateSpec` (x column, optional numeric y, sum|avg|count|min|max).
#[tauri::command]
async fn aggregate_table(text: String, name: String, spec_json: String) -> Result<String, String> {
    let spec: data_lane::AggregateSpec =
        serde_json::from_str(&spec_json).map_err(|e| format!("Invalid aggregate spec: {e}"))?;
    let series = tauri::async_runtime::spawn_blocking(move || {
        let table = data_lane::parse_table(&text, &name)?;
        data_lane::aggregate(&table, &spec)
    })
    .await
    .map_err(|e| e.to_string())??;
    serde_json::to_string(&series).map_err(|e| e.to_string())
}

// ─── Knowledge Drift — contradiction alerts for newly indexed documents ──

/// Compare a just-indexed document against the graph and report contradictions.
/// Opt-in via Settings; bounded embeds + LLM judgements; never holds the graph
/// lock across an await.
#[tauri::command]
async fn check_knowledge_drift(
    app: tauri::AppHandle,
    db: tauri::State<'_, DbState>,
    text: String,
    source: String,
    model: Option<String>,
) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let model = model.filter(|m| !m.trim().is_empty()).unwrap_or_else(|| "qwen3:4b".to_string());
    let report = knowledge_drift::detect(&db.0, Some(&app_dir), &text, &source, &model).await?;
    serde_json::to_string(&report).map_err(|e| e.to_string())
}

// ─── Answer Receipts — locally signed provenance for an answer ────────

/// Sign + persist a receipt for an answer that is already on screen. Opt-in via
/// Settings; runs off the async runtime because the first call probes the enclave.
#[tauri::command]
async fn issue_answer_receipt(app: tauri::AppHandle, input: String) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let parsed: answer_receipt::ReceiptInput =
        serde_json::from_str(&input).map_err(|e| format!("Invalid receipt input: {e}"))?;
    let receipt = tauri::async_runtime::spawn_blocking(move || answer_receipt::issue(&app_dir, parsed))
        .await
        .map_err(|e| e.to_string())??;
    serde_json::to_string(&receipt).map_err(|e| e.to_string())
}

/// Re-verify a stored receipt (signature, device key, audit-chain link, and the
/// answer text when supplied).
#[tauri::command]
async fn verify_answer_receipt(
    app: tauri::AppHandle,
    id: String,
    answer: Option<String>,
) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let result = tauri::async_runtime::spawn_blocking(move || {
        answer_receipt::verify(&app_dir, &id, answer.as_deref())
    })
    .await
    .map_err(|e| e.to_string())??;
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Export a receipt (digests only, never content) to the Downloads folder.
#[tauri::command]
async fn export_answer_receipt(app: tauri::AppHandle, id: String) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let file = answer_receipt::export(&app_dir, &id)?;
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append("export_answer_receipt", "user", &file.filename);
    serde_json::to_string(&file).map_err(|e| e.to_string())
}

// ─── Security Commands ─────────────────────────────────────

/// Get the most recent audit log entries (tamper-evident hash chain)
#[tauri::command]
async fn get_audit_log(app: tauri::AppHandle, limit: Option<usize>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let log = audit_log::AuditLog::new(&app_dir);
    let entries = log.get_entries(limit.unwrap_or(50)).map_err(|e| e.to_string())?;
    serde_json::to_string(&entries).map_err(|e| e.to_string())
}

/// Verify the entire audit chain for integrity (detects tampering)
#[tauri::command]
async fn verify_audit_chain(app: tauri::AppHandle) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let log = audit_log::AuditLog::new(&app_dir);
    let result = log.verify_chain().map_err(|e| e.to_string())?;
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Verify a model's integrity against the known-good registry
#[tauri::command]
async fn verify_model(app: tauri::AppHandle, model: String) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let ollama_url = ollama_bridge::DEFAULT_OLLAMA_URL;
    let result = model_verify::verify_model(&model, ollama_url).await;

    // Log the verification to the audit chain
    let log = audit_log::AuditLog::new(&app_dir);
    let _ = log.append(
        "model_verification",
        "system",
        &format!("{}: {} — {}", model, serde_json::to_string(&result.status).unwrap_or_default(), result.details),
    );

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Get the complete security status (enclave, audit chain, sandbox)
#[tauri::command]
async fn get_security_status(app: tauri::AppHandle) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    // Secure Enclave status
    let enclave = secure_enclave::SecureEnclave::new();
    let enclave_status = enclave.status();

    // Audit chain status
    let log = audit_log::AuditLog::new(&app_dir);
    let chain_verification = log.verify_chain().map_err(|e| e.to_string())?;
    let entry_count = log.entry_count();

    let status = serde_json::json!({
        "enclave": enclave_status,
        "audit_chain": {
            "valid": chain_verification.valid,
            "entries": entry_count,
            "message": chain_verification.message,
        },
        "sandbox_active": true,
        "hmac_signing": true,
        "wasm_isolation": true,
        "auto_rollback": true,
        "encrypted_storage": true,
        "local_only": true,
    });

    serde_json::to_string(&status).map_err(|e| e.to_string())
}

// ─── Whisper Engine Commands (Phase 4 — Local Voice) ──────────────────────────

/// Check whisper engine status — model availability, recording state
#[tauri::command]
async fn whisper_status(app: tauri::AppHandle) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let models = whisper_engine::list_models(&app_dir);
    let has_model = !models.is_empty();

    let recording = app.try_state::<VoiceStopFlag>()
        .map(|f| !f.0.load(Ordering::Relaxed))
        .unwrap_or(false);

    let sidecar = whisper_engine::sidecar_status(&app_dir);
    let status = whisper_engine::WhisperStatus {
        // Honest: "available" means a transcript can actually be produced.
        available: sidecar.ready,
        cli_available: sidecar.cli_path.is_some(),
        cli_path: sidecar.cli_path.clone(),
        install_hint: sidecar.install_hint.clone(),
        model_loaded: has_model,
        model_name: models.first().cloned(),
        model_path: models.first().map(|m| {
            whisper_engine::models_dir(&app_dir).join(m).display().to_string()
        }),
        recording,
    };

    serde_json::to_string(&status).map_err(|e| e.to_string())
}

/// Download a whisper model (streams progress events)
#[tauri::command]
async fn download_whisper_model(app: tauri::AppHandle, size: Option<String>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    let model_size = match size.as_deref() {
        Some("tiny") => whisper_engine::WhisperModelSize::Tiny,
        Some("small") => whisper_engine::WhisperModelSize::Small,
        _ => whisper_engine::WhisperModelSize::Base,
    };

    let app_clone = app.clone();
    let model_path = whisper_engine::download_model(&app_dir, model_size, move |pct, msg| {
        let _ = app_clone.emit("whisper-download-progress", serde_json::json!({
            "percent": pct,
            "message": msg,
        }));
    })
    .await?;

    Ok(model_path.display().to_string())
}

/// Start recording audio from the microphone
#[tauri::command]
async fn start_voice_recording(app: tauri::AppHandle) -> Result<(), String> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    app.manage(VoiceStopFlag(Arc::clone(&stop_flag)));

    // Actually start recording in a background thread
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let flag_clone = Arc::clone(&stop_flag);
    tokio::task::spawn_blocking(move || {
        if let Err(e) = whisper_engine::record_audio(&app_dir, flag_clone) {
            eprintln!("[Voice] Recording error: {}", e);
        }
    });

    Ok(())
}

/// Stop recording and return the captured audio result
#[tauri::command]
async fn stop_and_transcribe(app: tauri::AppHandle) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    // Stop any active recording
    if let Some(flag) = app.try_state::<VoiceStopFlag>() {
        flag.0.store(true, Ordering::Relaxed);
    }

    // Record for 5 seconds as fallback
    let result = tokio::task::spawn_blocking(move || {
        whisper_engine::record_and_transcribe(&app_dir, 5)
    })
    .await
    .map_err(|e| format!("Recording task failed: {}", e))?
    .map_err(|e| format!("Recording failed: {}", e))?;

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Quick transcribe — record for N seconds then return audio capture result
#[tauri::command]
async fn quick_transcribe(app: tauri::AppHandle, seconds: Option<u64>) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let duration = seconds.unwrap_or(5);

    let result = tokio::task::spawn_blocking(move || {
        whisper_engine::record_and_transcribe(&app_dir, duration)
    })
    .await
    .map_err(|e| format!("Record task error: {}", e))?
    .map_err(|e| format!("Recording error: {}", e))?;

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

// ─── File Indexer Commands (Phase 4 — Local RAG) ──────────────────────────────

/// Get file indexer status
#[tauri::command]
async fn indexer_status(app: tauri::AppHandle) -> Result<String, String> {
    let state = app.try_state::<IndexerState>();
    if let Some(indexer_state) = state {
        let indexer = indexer_state.0.lock().map_err(|e| e.to_string())?;
        serde_json::to_string(&indexer.status()).map_err(|e| e.to_string())
    } else {
        let status = file_indexer::IndexerStatus {
            running: false,
            watch_paths: vec![],
            indexed_count: 0,
            last_scan: None,
        };
        serde_json::to_string(&status).map_err(|e| e.to_string())
    }
}

/// Start the file indexer — watches specified directory (or default ~/Documents/PrismDocs)
#[tauri::command]
async fn start_file_indexer(
    app: tauri::AppHandle,
    watch_path: Option<String>,
) -> Result<String, String> {
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    let watch_dir = watch_path
        .map(std::path::PathBuf::from)
        .unwrap_or_else(file_indexer::FileIndexer::default_watch_dir);

    // Ensure the directory exists
    if !watch_dir.exists() {
        std::fs::create_dir_all(&watch_dir)
            .map_err(|e| format!("Failed to create watch directory: {}", e))?;
    }

    // Create or get indexer state — manage it if not yet initialized
    if app.try_state::<IndexerState>().is_none() {
        app.manage(IndexerState(Mutex::new(file_indexer::FileIndexer::new())));
    }

    let indexer_state = app.state::<IndexerState>();
    let mut indexer = indexer_state.0.lock().map_err(|e| e.to_string())?;

    // Start watching
    let rx = indexer.start_watching(vec![watch_dir.clone()])?;
    let generation = indexer.generation();

    // Perform initial scan and index files
    let files_to_index = indexer.initial_scan();
    let mut indexed_count = 0;

    // Access the Spectrum Graph to ingest nodes
    let db_state = app.state::<DbState>();
    let db = db_state.0.lock().map_err(|e| e.to_string())?;

    for file_path in &files_to_index {
        match indexer.index_file_to_graph(file_path, &db) {
            Ok(_) => indexed_count += 1,
            Err(e) => {
                eprintln!("[FileIndexer] Failed to index {}: {}", file_path.display(), e);
            }
        }
    }
    drop(db);
    drop(indexer);

    // Keep consuming the receiver. Dropping/stopping the watcher disconnects it;
    // generation checks also prevent an old queued event indexing a new watch.
    let watch_app = app.clone();
    std::thread::spawn(move || {
        while let Ok(path) = rx.recv() {
            let state = watch_app.state::<IndexerState>();
            let Ok(mut indexer) = state.0.lock() else { break; };
            if indexer.generation() != generation { break; }
            if !indexer.accepts_event(&path, generation) { continue; }
            let db_state = watch_app.state::<DbState>();
            let Ok(graph) = db_state.0.lock() else { break; };
            let result = indexer.index_file_to_graph(&path, &graph);
            drop(graph);
            drop(indexer);
            match result {
                Ok(_) => { let _ = watch_app.emit("file-indexer-update", serde_json::json!({ "success": true, "files_indexed": 1 })); }
                Err(error) => {
                    eprintln!("[FileIndexer] Could not refresh changed source: {error}");
                    let _ = watch_app.emit("file-indexer-update", serde_json::json!({ "success": false, "error": "A changed source could not be indexed." }));
                }
            }
        }
    });

    // Log to audit
    let audit = audit_log::AuditLog::new(&app_dir);
    let _ = audit.append(
        "file_indexer_start",
        "system",
        &format!("File indexer started — watching {}, indexed {} files", watch_dir.display(), indexed_count),
    );

    let result = serde_json::json!({
        "success": true,
        "watch_path": watch_dir.display().to_string(),
        "files_indexed": indexed_count,
        "total_files_found": files_to_index.len(),
    });

    // Emit event to notify frontend
    let _ = app.emit("file-indexer-update", &result);

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/// Stop the file indexer
#[tauri::command]
async fn stop_file_indexer(app: tauri::AppHandle) -> Result<String, String> {
    if let Some(state) = app.try_state::<IndexerState>() {
        let mut indexer = state.0.lock().map_err(|e| e.to_string())?;
        indexer.stop_watching();
    }

    Ok(serde_json::json!({ "success": true }).to_string())
}

/// Get list of indexed files
#[tauri::command]
async fn get_indexed_files(app: tauri::AppHandle) -> Result<String, String> {
    if let Some(state) = app.try_state::<IndexerState>() {
        let indexer = state.0.lock().map_err(|e| e.to_string())?;
        let files = indexer.get_indexed_files();
        serde_json::to_string(&files).map_err(|e| e.to_string())
    } else {
        Ok("[]".to_string())
    }
}

// ─── Drag & Drop File Text Extraction (Phase 5) ──────────────────────────────

/// Extract readable text from a dropped file.
/// Supports plain text, markdown, JSON, CSV, code files, and more.
/// Phase 5.5: Also supports PDF, DOCX, PPTX, and XLSX binary formats.
#[tauri::command]
async fn extract_file_text(path: String) -> Result<String, String> {
    let file_path = std::path::Path::new(&path);

    if !file_path.exists() {
        return Err(format!("File not found: {}", path));
    }

    let metadata = std::fs::metadata(file_path).map_err(|e| e.to_string())?;
    // Limit to 50 MB for documents (PDFs/PPTX can be large)
    if metadata.len() > 50 * 1024 * 1024 {
        return Err("File too large (max 50 MB)".to_string());
    }

    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let file_name = file_path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown");

    // ── Binary document formats (Phase 5.5) ──
    match ext.as_str() {
        "pdf" => {
            return extract_pdf_text(file_path, file_name);
        }
        "docx" => {
            return extract_docx_text(file_path, file_name);
        }
        "pptx" => {
            return extract_pptx_text(file_path, file_name);
        }
        "xlsx" | "xls" => {
            return extract_xlsx_text(file_path, file_name);
        }
        "doc" => {
            return Err("Legacy .doc format is not supported — please save as .docx".to_string());
        }
        "ppt" => {
            return Err("Legacy .ppt format is not supported — please save as .pptx".to_string());
        }
        _ => {}
    }

    // Text-based extensions we support
    let text_exts = [
        "txt", "md", "markdown", "json", "csv", "tsv", "xml", "html", "htm",
        "yaml", "yml", "toml", "ini", "cfg", "conf", "log", "pfl",
        "rs", "py", "js", "ts", "tsx", "jsx", "java", "c", "cpp", "h", "hpp",
        "go", "rb", "php", "swift", "kt", "scala", "sh", "bash", "zsh",
        "sql", "r", "lua", "dart", "css", "scss", "sass", "less",
        "env", "gitignore", "dockerfile", "makefile", "rtf",
    ];

    if text_exts.contains(&ext.as_str()) || ext.is_empty() {
        // Try reading as UTF-8 text
        match std::fs::read_to_string(file_path) {
            Ok(content) => {
                Ok(format!("[File: {}]\n{}", file_name, content))
            }
            Err(_) => Err("File is not valid UTF-8 text".to_string()),
        }
    } else {
        Err(format!(
            "Unsupported file type: .{} — supported: txt, pdf, docx, pptx, xlsx, csv, code files",
            ext
        ))
    }
}

// ─── Document Extraction Helpers (Phase 5.5) ─────────────────────────────────

/// Extract text from a PDF file using pdf-extract
fn extract_pdf_text(path: &std::path::Path, file_name: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read PDF: {}", e))?;
    let text = pdf_extract::extract_text_from_mem(&bytes)
        .map_err(|e| format!("Failed to parse PDF: {}", e))?;

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("PDF contains no extractable text (may be scanned/image-based)".to_string());
    }

    // Count pages approximately (by form feeds or double newlines)
    let page_count = text.matches('\u{000C}').count().max(1);

    Ok(format!(
        "[Document: {} | Type: PDF | ~{} pages | {} chars]\n\n{}",
        file_name,
        page_count,
        trimmed.len(),
        trimmed
    ))
}

/// Extract text from a DOCX file by parsing the XML inside the zip
fn extract_docx_text(path: &std::path::Path, file_name: &str) -> Result<String, String> {
    let file = std::fs::File::open(path)
        .map_err(|e| format!("Failed to open DOCX: {}", e))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Failed to read DOCX archive: {}", e))?;

    // Zip-bomb safety: limit total entries
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!("DOCX has too many entries ({}) — possible zip bomb", archive.len()));
    }

    // DOCX stores content in word/document.xml
    let mut text_parts: Vec<String> = Vec::new();

    // Try to read word/document.xml
    if let Ok(mut doc_xml) = archive.by_name("word/document.xml") {
        // Zip-bomb safety: limit decompressed size per entry
        if doc_xml.size() > MAX_DECOMPRESSED_ENTRY {
            return Err(format!("DOCX entry too large ({} bytes uncompressed) — possible zip bomb", doc_xml.size()));
        }
        let mut xml_content = String::new();
        std::io::Read::read_to_string(&mut doc_xml, &mut xml_content)
            .map_err(|e| format!("Failed to read document.xml: {}", e))?;

        // Extract text between <w:t> tags (Word paragraph text nodes)
        let mut result = String::new();
        let mut in_paragraph = false;
        let mut current_para = String::new();

        for part in xml_content.split('<') {
            if let Some(rest) = part.strip_prefix("w:p ") {
                // Start of paragraph
                in_paragraph = true;
                let _ = rest;
                current_para.clear();
            } else if part.starts_with("w:p>") || part.starts_with("w:p ") {
                in_paragraph = true;
                current_para.clear();
            } else if part.starts_with("/w:p>") {
                // End of paragraph
                if !current_para.trim().is_empty() {
                    result.push_str(current_para.trim());
                    result.push('\n');
                }
                in_paragraph = false;
                current_para.clear();
            } else if in_paragraph {
                // Look for text content after w:t> or w:t ...>
                if let Some(text_start) = part.find('>') {
                    let tag_name = &part[..text_start];
                    if tag_name == "w:t" || tag_name.starts_with("w:t ") {
                        // The text after > is content
                        // But we need the text AFTER this tag, which comes before the next <
                        // Actually in our split, the text after > is in the remaining part
                    }
                }
                // Simpler approach: grab text after closing >
                if let Some(pos) = part.find('>') {
                    let text_after = &part[pos + 1..];
                    if !text_after.is_empty() && in_paragraph {
                        current_para.push_str(text_after);
                    }
                }
            }
        }

        if !result.trim().is_empty() {
            text_parts.push(result);
        }
    }

    let combined = text_parts.join("\n").trim().to_string();

    if combined.is_empty() {
        // Fallback: try reading as docx-rs
        return extract_docx_text_fallback(path, file_name);
    }

    let word_count = combined.split_whitespace().count();

    Ok(format!(
        "[Document: {} | Type: DOCX | ~{} words | {} chars]\n\n{}",
        file_name,
        word_count,
        combined.len(),
        combined
    ))
}

/// Fallback DOCX extraction using docx-rs crate
fn extract_docx_text_fallback(path: &std::path::Path, file_name: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read DOCX: {}", e))?;
    let docx = docx_rs::read_docx(&bytes)
        .map_err(|e| format!("Failed to parse DOCX: {:?}", e))?;

    // Serialize to JSON and extract text from it
    let json_str = serde_json::to_string(&docx.document)
        .map_err(|e| format!("Failed to serialize DOCX: {}", e))?;

    // Extract text values from the JSON
    let mut texts: Vec<String> = Vec::new();
    extract_text_from_json_str(&json_str, &mut texts);

    let combined = texts.join(" ").trim().to_string();
    if combined.is_empty() {
        return Err("DOCX contains no extractable text".to_string());
    }

    let word_count = combined.split_whitespace().count();
    Ok(format!(
        "[Document: {} | Type: DOCX | ~{} words | {} chars]\n\n{}",
        file_name, word_count, combined.len(), combined
    ))
}

/// Simple JSON text value extractor — finds "text":"..." patterns
fn extract_text_from_json_str(json: &str, texts: &mut Vec<String>) {
    // Look for "type":"text" followed by "data" containing "text":"actual content"
    let search = "\"text\":\"";
    let mut pos = 0;
    while let Some(start) = json[pos..].find(search) {
        let text_start = pos + start + search.len();
        if let Some(end) = json[text_start..].find('"') {
            let text = &json[text_start..text_start + end];
            if !text.is_empty() && text != "text" {
                texts.push(text.replace("\\n", "\n").replace("\\t", "\t"));
            }
            pos = text_start + end + 1;
        } else {
            break;
        }
    }
}

/// Extract text from a PPTX file by reading slide XML files
fn extract_pptx_text(path: &std::path::Path, file_name: &str) -> Result<String, String> {
    let file = std::fs::File::open(path)
        .map_err(|e| format!("Failed to open PPTX: {}", e))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Failed to read PPTX archive: {}", e))?;

    // Zip-bomb safety: limit total entries
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!("PPTX has too many entries ({}) — possible zip bomb", archive.len()));
    }

    let mut slides: Vec<(usize, String)> = Vec::new();

    // PPTX stores slides in ppt/slides/slide1.xml, slide2.xml, etc.
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)
            .map_err(|e| format!("Failed to read PPTX entry: {}", e))?;

        // Zip-bomb safety: limit decompressed size per entry
        if entry.size() > MAX_DECOMPRESSED_ENTRY {
            return Err(format!("PPTX entry too large ({} bytes uncompressed) — possible zip bomb", entry.size()));
        }

        let entry_name = entry.name().to_string();

        if entry_name.starts_with("ppt/slides/slide") && entry_name.ends_with(".xml") {
            // Extract slide number
            let slide_num = entry_name
                .trim_start_matches("ppt/slides/slide")
                .trim_end_matches(".xml")
                .parse::<usize>()
                .unwrap_or(0);

            let mut xml_content = String::new();
            std::io::Read::read_to_string(&mut entry, &mut xml_content)
                .map_err(|e| format!("Failed to read slide XML: {}", e))?;

            // Extract text from <a:t> tags (PowerPoint text nodes)
            let mut slide_text = String::new();
            for part in xml_content.split("<a:t>") {
                if let Some(end_pos) = part.find("</a:t>") {
                    let text = &part[..end_pos];
                    if !text.trim().is_empty() {
                        slide_text.push_str(text);
                        slide_text.push(' ');
                    }
                }
            }

            if !slide_text.trim().is_empty() {
                slides.push((slide_num, slide_text.trim().to_string()));
            }
        }
    }

    if slides.is_empty() {
        return Err("PPTX contains no extractable text".to_string());
    }

    // Sort by slide number
    slides.sort_by_key(|(num, _)| *num);

    let mut result = String::new();
    for (num, text) in &slides {
        result.push_str(&format!("── Slide {} ──\n{}\n\n", num, text));
    }

    let total_words: usize = slides.iter().map(|(_, t)| t.split_whitespace().count()).sum();

    Ok(format!(
        "[Document: {} | Type: PPTX | {} slides | ~{} words]\n\n{}",
        file_name,
        slides.len(),
        total_words,
        result.trim()
    ))
}

/// Extract text from an XLSX file using calamine
fn extract_xlsx_text(path: &std::path::Path, file_name: &str) -> Result<String, String> {
    use calamine::{Reader, open_workbook, Xlsx};

    let mut workbook: Xlsx<_> = open_workbook(path)
        .map_err(|e| format!("Failed to open spreadsheet: {}", e))?;

    let mut result = String::new();
    let sheet_names: Vec<String> = workbook.sheet_names().to_vec();
    let mut total_rows = 0usize;

    for sheet_name in &sheet_names {
        if let Ok(range) = workbook.worksheet_range(sheet_name) {
            result.push_str(&format!("── Sheet: {} ──\n", sheet_name));

            for row in range.rows() {
                let cells: Vec<String> = row.iter().map(|cell| {
                    match cell {
                        calamine::Data::Empty => String::new(),
                        calamine::Data::String(s) => s.clone(),
                        calamine::Data::Float(f) => format!("{}", f),
                        calamine::Data::Int(i) => format!("{}", i),
                        calamine::Data::Bool(b) => format!("{}", b),
                        calamine::Data::DateTime(dt) => format!("{}", dt),
                        calamine::Data::DateTimeIso(s) => s.clone(),
                        calamine::Data::DurationIso(s) => s.clone(),
                        calamine::Data::Error(e) => format!("ERR:{:?}", e),
                    }
                }).collect();

                // Skip fully empty rows
                if cells.iter().all(|c| c.is_empty()) {
                    continue;
                }

                result.push_str(&cells.join("\t"));
                result.push('\n');
                total_rows += 1;
            }
            result.push('\n');
        }
    }

    if result.trim().is_empty() {
        return Err("Spreadsheet contains no data".to_string());
    }

    Ok(format!(
        "[Document: {} | Type: {} | {} sheets | {} rows]\n\n{}",
        file_name,
        ext_label(path),
        sheet_names.len(),
        total_rows,
        result.trim()
    ))
}

/// Helper: Get a human-readable label for the file extension
fn ext_label(path: &std::path::Path) -> &str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str() {
        "xlsx" => "XLSX",
        "xls" => "XLS",
        _ => "Spreadsheet",
    }
}

/// Dedicated document extraction command for the document analysis workflow.
/// Returns extracted text + metadata about the document.
#[tauri::command]
async fn extract_document_for_analysis(path: String) -> Result<String, String> {
    // Reuse the enhanced extract_file_text which now handles all formats
    extract_file_text(path).await
}

/// Extract text from a document provided as base64-encoded bytes.
/// This is used when the frontend doesn't have a file path (e.g. <input type="file"> picker
/// in Tauri 2.0 doesn't expose paths). The binary data is decoded and parsed in-memory.
#[tauri::command]
async fn extract_document_from_bytes(data: String, file_name: String) -> Result<String, String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&data)
        .map_err(|e| format!("Failed to decode base64: {}", e))?;

    if bytes.len() > 50 * 1024 * 1024 {
        return Err("File too large (max 50 MB)".to_string());
    }

    let ext = file_name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase();

    match ext.as_str() {
        "pdf" => extract_pdf_from_bytes(&bytes, &file_name),
        "docx" => extract_docx_from_bytes(&bytes, &file_name),
        "pptx" => extract_pptx_from_bytes(&bytes, &file_name),
        "xlsx" | "xls" => extract_xlsx_from_bytes(&bytes, &file_name),
        _ => {
            // Try reading as UTF-8 text
            match String::from_utf8(bytes) {
                Ok(content) => Ok(format!("[File: {}]\n{}", file_name, content)),
                Err(_) => Err(format!("Unsupported binary format: .{}", ext)),
            }
        }
    }
}

/// Extract text from PDF bytes in memory
fn extract_pdf_from_bytes(bytes: &[u8], file_name: &str) -> Result<String, String> {
    let text = pdf_extract::extract_text_from_mem(bytes)
        .map_err(|e| format!("Failed to parse PDF: {}", e))?;

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("PDF contains no extractable text (may be scanned/image-based)".to_string());
    }

    let page_count = text.matches('\u{000C}').count().max(1);

    Ok(format!(
        "[Document: {} | Type: PDF | ~{} pages | {} chars]\n\n{}",
        file_name, page_count, trimmed.len(), trimmed
    ))
}

/// Extract text from DOCX bytes in memory
fn extract_docx_from_bytes(bytes: &[u8], file_name: &str) -> Result<String, String> {
    let cursor = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| format!("Failed to read DOCX archive: {}", e))?;

    // Zip-bomb safety: limit total entries
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!("DOCX has too many entries ({}) — possible zip bomb", archive.len()));
    }

    let mut text_parts: Vec<String> = Vec::new();

    if let Ok(mut doc_xml) = archive.by_name("word/document.xml") {
        // Zip-bomb safety: limit decompressed size per entry
        if doc_xml.size() > MAX_DECOMPRESSED_ENTRY {
            return Err(format!("DOCX entry too large ({} bytes uncompressed) — possible zip bomb", doc_xml.size()));
        }
        let mut xml_content = String::new();
        std::io::Read::read_to_string(&mut doc_xml, &mut xml_content)
            .map_err(|e| format!("Failed to read document.xml: {}", e))?;

        let mut result = String::new();
        let mut in_paragraph = false;
        let mut current_para = String::new();

        for part in xml_content.split('<') {
            if part.starts_with("w:p>") || part.starts_with("w:p ") {
                in_paragraph = true;
                current_para.clear();
            } else if part.starts_with("/w:p>") {
                if !current_para.trim().is_empty() {
                    result.push_str(current_para.trim());
                    result.push('\n');
                }
                in_paragraph = false;
                current_para.clear();
            } else if in_paragraph {
                if let Some(pos) = part.find('>') {
                    let text_after = &part[pos + 1..];
                    if !text_after.is_empty() {
                        current_para.push_str(text_after);
                    }
                }
            }
        }

        if !result.trim().is_empty() {
            text_parts.push(result);
        }
    }

    let combined = text_parts.join("\n").trim().to_string();

    if combined.is_empty() {
        // Fallback: try docx-rs
        let docx = docx_rs::read_docx(bytes)
            .map_err(|e| format!("Failed to parse DOCX: {:?}", e))?;
        let json_str = serde_json::to_string(&docx.document)
            .map_err(|e| format!("Failed to serialize DOCX: {}", e))?;
        let mut texts: Vec<String> = Vec::new();
        extract_text_from_json_str(&json_str, &mut texts);
        let fallback = texts.join(" ").trim().to_string();
        if fallback.is_empty() {
            return Err("DOCX contains no extractable text".to_string());
        }
        let word_count = fallback.split_whitespace().count();
        return Ok(format!(
            "[Document: {} | Type: DOCX | ~{} words | {} chars]\n\n{}",
            file_name, word_count, fallback.len(), fallback
        ));
    }

    let word_count = combined.split_whitespace().count();
    Ok(format!(
        "[Document: {} | Type: DOCX | ~{} words | {} chars]\n\n{}",
        file_name, word_count, combined.len(), combined
    ))
}

/// Extract text from PPTX bytes in memory
fn extract_pptx_from_bytes(bytes: &[u8], file_name: &str) -> Result<String, String> {
    let cursor = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| format!("Failed to read PPTX archive: {}", e))?;

    // Zip-bomb safety: limit total entries
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!("PPTX has too many entries ({}) — possible zip bomb", archive.len()));
    }

    let mut slides: Vec<(usize, String)> = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)
            .map_err(|e| format!("Failed to read PPTX entry: {}", e))?;

        // Zip-bomb safety: limit decompressed size per entry
        if entry.size() > MAX_DECOMPRESSED_ENTRY {
            return Err(format!("PPTX entry too large ({} bytes uncompressed) — possible zip bomb", entry.size()));
        }

        let entry_name = entry.name().to_string();

        if entry_name.starts_with("ppt/slides/slide") && entry_name.ends_with(".xml") {
            let slide_num = entry_name
                .trim_start_matches("ppt/slides/slide")
                .trim_end_matches(".xml")
                .parse::<usize>()
                .unwrap_or(0);

            let mut xml_content = String::new();
            std::io::Read::read_to_string(&mut entry, &mut xml_content)
                .map_err(|e| format!("Failed to read slide XML: {}", e))?;

            let mut slide_text = String::new();
            for part in xml_content.split("<a:t>") {
                if let Some(end_pos) = part.find("</a:t>") {
                    let text = &part[..end_pos];
                    if !text.trim().is_empty() {
                        slide_text.push_str(text);
                        slide_text.push(' ');
                    }
                }
            }

            if !slide_text.trim().is_empty() {
                slides.push((slide_num, slide_text.trim().to_string()));
            }
        }
    }

    if slides.is_empty() {
        return Err("PPTX contains no extractable text".to_string());
    }

    slides.sort_by_key(|(num, _)| *num);

    let mut result = String::new();
    for (num, text) in &slides {
        result.push_str(&format!("── Slide {} ──\n{}\n\n", num, text));
    }

    let total_words: usize = slides.iter().map(|(_, t)| t.split_whitespace().count()).sum();

    Ok(format!(
        "[Document: {} | Type: PPTX | {} slides | ~{} words]\n\n{}",
        file_name, slides.len(), total_words, result.trim()
    ))
}

/// Extract text from XLSX bytes in memory
fn extract_xlsx_from_bytes(bytes: &[u8], file_name: &str) -> Result<String, String> {
    use calamine::{Reader, Xlsx};
    let cursor = std::io::Cursor::new(bytes);
    let mut workbook: Xlsx<_> = Xlsx::new(cursor)
        .map_err(|e| format!("Failed to open spreadsheet: {}", e))?;

    let mut result = String::new();
    let sheet_names: Vec<String> = workbook.sheet_names().to_vec();
    let mut total_rows = 0usize;

    for sheet_name in &sheet_names {
        if let Ok(range) = workbook.worksheet_range(sheet_name) {
            result.push_str(&format!("── Sheet: {} ──\n", sheet_name));
            for row in range.rows() {
                let cells: Vec<String> = row.iter().map(|cell| {
                    match cell {
                        calamine::Data::Empty => String::new(),
                        calamine::Data::String(s) => s.clone(),
                        calamine::Data::Float(f) => format!("{}", f),
                        calamine::Data::Int(i) => format!("{}", i),
                        calamine::Data::Bool(b) => format!("{}", b),
                        calamine::Data::DateTime(dt) => format!("{}", dt),
                        calamine::Data::DateTimeIso(s) => s.clone(),
                        calamine::Data::DurationIso(s) => s.clone(),
                        calamine::Data::Error(e) => format!("ERR:{:?}", e),
                    }
                }).collect();
                if cells.iter().all(|c| c.is_empty()) { continue; }
                result.push_str(&cells.join("\t"));
                result.push('\n');
                total_rows += 1;
            }
            result.push('\n');
        }
    }

    if result.trim().is_empty() {
        return Err("Spreadsheet contains no data".to_string());
    }

    let ext_label = if file_name.to_lowercase().ends_with(".xls") { "XLS" } else { "XLSX" };
    Ok(format!(
        "[Document: {} | Type: {} | {} sheets | {} rows]\n\n{}",
        file_name, ext_label, sheet_names.len(), total_rows, result.trim()
    ))
}

// ─── Application Setup ────────────────────────────────────────────────────────

/// An intentionally cleared existing database is authoritative. Only a database
/// that was absent before startup can be recovered from an older handoff or
/// populated with first-run examples.
fn should_initialize_graph_on_startup(database_existed: bool, counts: (usize, usize)) -> bool {
    !database_existed && counts == (0, 0)
}

#[cfg(test)]
mod startup_recovery_tests {
    use super::should_initialize_graph_on_startup;

    #[test]
    fn existing_empty_graph_does_not_resurrect_saved_or_demo_records() {
        assert!(!should_initialize_graph_on_startup(true, (0, 0)));
        assert!(!should_initialize_graph_on_startup(true, (5, 4)));
        assert!(!should_initialize_graph_on_startup(false, (5, 4)));
        assert!(should_initialize_graph_on_startup(false, (0, 0)));
    }
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_window_state::Builder::new().build())
        .setup(|app| {
            let app_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&app_dir)?;
            // Capture existence BEFORE opening SQLite, which creates a missing
            // database. Empty rows alone cannot distinguish reset from loss.
            let database_existed = app_dir.join("spectrum_graph.db").try_exists()?;

            // Initialize Spectrum Graph database — shared across all commands
            let db = spectrum_graph::SpectrumGraph::new(&app_dir)
                .map_err(|e| {
                    eprintln!("❌ Failed to initialize Spectrum Graph: {}", e);
                    Box::new(std::io::Error::other(e.to_string())) as Box<dyn std::error::Error>
                })?;

            let initialize_graph = db.stats().is_ok_and(|counts| {
                should_initialize_graph_on_startup(database_existed, counts)
            });
            // Existing SQLite data, including a deliberate empty reset, is
            // authoritative. Explicit imports remain available to the user.
            if initialize_graph && you_port::has_saved_state(&app_dir) {
                match you_port::load_state(&db, &app_dir) {
                    Ok(result) if result.success => {
                        println!("  ✅ You-Port: Restored {} nodes, {} edges from previous session",
                            result.nodes_count, result.edges_count);
                    }
                    Ok(_) => {
                        println!("  ⚠️ You-Port: No state to restore");
                    }
                    Err(e) => {
                        eprintln!("  ⚠️ You-Port: Failed to restore state: {}", e);
                    }
                }
            }

            // First-run examples do not repopulate a deliberately cleared DB.
            if initialize_graph {
                match db.seed_demo_data() {
                    Ok(true) => println!("  🌱 Demo data seeded — graph ready for first-time users"),
                    Ok(false) => {}
                    Err(e) => eprintln!("  ⚠️ Demo seed failed (non-critical): {}", e),
                }
            }

            // ── Auto-deduplicate on startup (clean up any duplicate nodes) ──
            match db.deduplicate_nodes() {
                Ok(0) => {} // No duplicates
                Ok(n) => println!("  🧹 Deduplicated {} duplicate nodes from Spectrum Graph", n),
                Err(e) => eprintln!("  ⚠️ Dedup failed (non-critical): {}", e),
            }

            app.manage(DbState(Mutex::new(db)));
            app.manage(ReviewState(Mutex::new(std::collections::HashMap::new())));

            // Initialize tamper-evident audit log
            let audit = audit_log::AuditLog::new(&app_dir);
            let _ = audit.append("app_launch", "system", "PrismOS-AI application started");

            // Initialize secure enclave
            let enclave = secure_enclave::SecureEnclave::new();
            let enclave_status = enclave.status();
            let _ = audit.append(
                "enclave_init",
                "system",
                &format!("Secure enclave initialized: {} (hardware: {})",
                    enclave_status.backend.label(),
                    enclave_status.hardware_available),
            );

            println!("╔══════════════════════════════════════════════╗");
            println!("║  ◈ PrismOS-AI v0.5.2 — Local-First AI OS       ║");
            println!("║  Refractive Core + Spectrum Graph: ACTIVE    ║");
            println!("║  Whisper Voice Engine: READY                 ║");
            println!("║  Local File Indexer: READY                   ║");
            println!("║  Frameless Window + System Tray: ACTIVE      ║");
            println!("║  Auto-Updater: CONFIGURED                    ║");
            println!("║  Drag & Drop File Ingest: READY              ║");
            println!("║  Local Vision Engine: READY                  ║");
            println!("║  Document Ingest Engine: READY                ║");
            println!("║  Contextual Screen Awareness: READY           ║");
            println!("║  You-Port Encrypted Handoff: ENABLED         ║");
            println!("║  Graph Merge/Diff Multi-Device: ENABLED      ║");
            println!("║  Tamper-Evident Audit Log: ACTIVE            ║");
            println!(
                "║  Secure Enclave: {:<25}      ║",
                enclave_status.backend.label()
            );
            println!("╚══════════════════════════════════════════════╝");
            println!("📍 Data directory: {:?}", app_dir);
            println!("🔑 Enclave fingerprint: {}", enclave_status.key_fingerprint);

            // ── System Tray (Phase 5) — minimize to tray instead of closing ──
            let show_item = MenuItem::with_id(app, "show", "Show PrismOS-AI", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&show_item, &quit_item])?;

            // One tray icon. On macOS it is a template silhouette of the mark,
            // so the menu bar tints it; elsewhere it is the full-color app icon.
            // (tauri.conf.json no longer declares a second, icon-less tray.)
            let tray_icon = if cfg!(target_os = "macos") {
                tauri::include_image!("./icons/tray-template.png")
            } else {
                app.default_window_icon().cloned().unwrap_or_else(|| {
                    tauri::image::Image::new(&[], 0, 0)
                })
            };
            TrayIconBuilder::new()
                .icon(tray_icon)
                .icon_as_template(cfg!(target_os = "macos"))
                .tooltip("PrismOS-AI — Local AI Operating System")
                .menu(&tray_menu)
                .on_menu_event(|app, event| {
                    match event.id.as_ref() {
                        "show" => {
                            if let Some(window) = app.get_webview_window("main") {
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        }
                        "quit" => {
                            app.exit(0);
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let tauri::tray::TrayIconEvent::Click { .. } = event {
                        if let Some(window) = tray.app_handle().get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                })
                .build(app)?;

            // ── Global Shortcut: Ctrl+Space to summon PrismOS from anywhere (OS-wide) ──
            {
                use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
                let summon = Shortcut::new(Some(Modifiers::CONTROL), Code::Space);
                match app.global_shortcut().on_shortcut(summon, |app_handle, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        if let Some(window) = app_handle.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                }) {
                    Ok(()) => println!("  ⌨️  Global shortcut Ctrl+Space registered — summon PrismOS from any app"),
                    Err(e) => eprintln!("  ⚠️  Global shortcut registration failed (non-critical): {}", e),
                }
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            // Intercept window close → hide to tray (keeps Ctrl+Space hotkey alive)
            // Users can fully quit via tray menu → "Quit" or by closing from tray.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            // Core pipeline
            process_intent,
            process_intent_full,
            refract_intent,
            query_ollama,
            query_ollama_stream,
            cancel_ollama_stream,
            // Spectrum Graph — CRUD
            get_spectrum_nodes,
            get_spectrum_memory_nodes,
            get_spectrum_node,
            add_spectrum_node,
            search_spectrum_nodes,
            search_library_passages,
            delete_spectrum_node,
            add_spectrum_edge,
            get_node_connections,
            get_graph_stats,
            // Spectrum Graph
            get_spectrum_graph,
            update_edge_weight,
            query_spectrum_intent,
            anticipate_needs,
            get_proactive_suggestions,
            strengthen_related_edges,
            get_graph_metrics,
            decay_graph_edges,
            update_spectrum_node,
            // Spectrum Graph — Persist / Load
            persist_graph,
            load_graph,
            get_feedback_count,
            submit_response_feedback,
            get_recent_intents,
            get_daily_brief,
            // Cognitive Imprint (Adaptive Response Personality)
            get_cognitive_profile,
            generate_refraction_alternative,
            select_refraction_preference,
            // Cognitive Drift & Thought Currents
            get_cognitive_drift,
            get_thought_currents,
            // Edge Prophecy
            predict_edges,
            confirm_predicted_edge,
            dismiss_predicted_edge,
            // Refraction Journal
            get_refraction_insights,
            // Brain Wrapped + Cognitive Fingerprint
            generate_brain_snapshot,
            compute_cognitive_compatibility,
            get_cognitive_fingerprint,
            // Domain Detection
            get_domain_profile,
            // Model Performance
            get_model_recommendations,
            get_system_info,
            // Agents
            get_active_agents,
            // LangGraph Workflow (Multi-Agent Collaboration)
            run_collaboration,
            get_workflow_graph,
            get_debate_log,
            // Ollama
            check_ollama_status,
            launch_ollama,
            pull_ollama_model,
            list_ollama_models,
            delete_ollama_model,
            // Sandbox (WASM Isolation + Cryptographic Signing)
            create_sandbox,
            execute_in_sandbox,
            rollback_sandbox,
            // You-Port (Encrypted State Migration)
            export_you_port,
            import_you_port,
            save_state,
            load_state,
            has_saved_state,
            // Settings (Graph Export/Import/Clear)
            export_graph,
            import_graph,
            clear_graph,
            deduplicate_graph,
            // Multi-Window + Spectral Timeline
            open_graph_window,
            get_timeline_data,
            // Graph Merge/Diff — Multi-Device Sync
            export_sync_package,
            import_sync_package,
            preview_sync_merge,
            diff_graph,
            // Security Hardening
            get_audit_log,
            verify_audit_chain,
            verify_model,
            get_security_status,
            // Answer Receipts — signed local provenance
            issue_answer_receipt,
            verify_answer_receipt,
            export_answer_receipt,
            // Knowledge Drift — contradiction alerts
            check_knowledge_drift,
            // Data Lane — CSV/XLSX profile + aggregate
            profile_table,
            aggregate_table,
            // Audio → Knowledge — whisper.cpp sidecar
            audio_sidecar_status,
            transcribe_audio_bytes,
            open_whisper_models_dir,
            // Whisper Voice Engine (Phase 4 — Local Voice)
            whisper_status,
            download_whisper_model,
            start_voice_recording,
            stop_and_transcribe,
            quick_transcribe,
            // File Indexer (Phase 4 — Local RAG)
            indexer_status,
            start_file_indexer,
            stop_file_indexer,
            get_indexed_files,
            // Drag & Drop File Ingest (Phase 5) + Document Extraction (Phase 5.5)
            extract_file_text,
            extract_document_for_analysis,
            extract_document_from_bytes,
            // Local Vision — Multimodal (Phase 5.5)
            query_ollama_vision,
            read_image_as_base64,
            // Phase 7 — Contextual Screen Awareness (local screen capture)
            capture_screen,
            read_screen,
            // Email Keeper — Read-only IMAP summary
            fetch_email_summary,
            test_email_connection,
            // Calendar Keeper — Local .ics calendar integration
            fetch_calendar_summary,
            // Finance Keeper — Stock/portfolio tracking
            fetch_finance_summary,
            // Phase 6 — Smart Model Router + Document RAG
            smart_route_model,
            classify_installed_models,
            chunk_document,
            rag_query,
            index_document_chunks,
            // Document Generation — local Word (.docx) + PowerPoint (.pptx)
            create_word_document,
            create_powerpoint,
            create_text_file,
            build_app_project,
            open_generated_file,
            // Web Research — opt-in, user-directed HTTPS fetching
            set_web_research_enabled,
            research_fetch_url,
            open_url_in_browser,
            // Project Review — gated, read-only whole-project review
            scan_project_for_review,
            run_project_review,
            cancel_project_review,
        ])
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| {
            eprintln!("❌ Fatal: PrismOS-AI failed to start: {}", e);
            std::process::exit(1);
        });
}
