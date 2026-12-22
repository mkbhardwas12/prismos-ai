//! Explicit, local-only knowledge feeding: reviewed packs, folders of your own
//! documents, and an embedding backfill. Dry-run is the default for every task.

use prismos_lib::knowledge_import::{embed_missing, import_pack, index_folder, ImportMode};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "Usage:\n\
  prismos-knowledge --app-dir DIR --pack-dir DIR [--dry-run | --apply]\n\
      Import a reviewed knowledge pack (manifest + sha256 per document).\n\
  prismos-knowledge --app-dir DIR --index-dir DIR [--dry-run | --apply]\n\
      Index a folder of your own text documents once, with the in-app indexer's rules (no background watcher).\n\
  prismos-knowledge --app-dir DIR --embed-missing [--limit N] [--dry-run | --apply]\n\
      Embed graph nodes that have no vector yet, so new knowledge is semantically searchable at once.\n\
Dry-run is the default: pack and folder dry runs never open the database; an embedding dry run only counts.\n\
Pack import and folder indexing make no network or model calls. --embed-missing --apply calls only the\n\
loopback Ollama daemon (127.0.0.1:11434) embedding model. Output contains source identities and counts, never document text.";

const DEFAULT_EMBED_LIMIT: usize = 100_000;

#[derive(Debug, PartialEq, Eq)]
enum Task {
    Pack(PathBuf),
    Index(PathBuf),
    Embed { limit: usize },
}

#[derive(Debug)]
struct Args {
    app_dir: PathBuf,
    task: Task,
    mode: ImportMode,
}

fn parse_args(values: impl IntoIterator<Item = String>) -> Result<Option<Args>, String> {
    let mut values = values.into_iter();
    let mut app_dir = None;
    let mut task: Option<Task> = None;
    let mut limit: Option<usize> = None;
    let mut selected_mode = None;
    let set_task = |task: &mut Option<Task>, next: Task| -> Result<(), String> {
        if task.replace(next).is_some() {
            return Err("Choose exactly one of --pack-dir, --index-dir or --embed-missing".into());
        }
        Ok(())
    };
    while let Some(value) = values.next() {
        match value.as_str() {
            "--help" | "-h" => return Ok(None),
            "--app-dir" | "--pack-dir" | "--index-dir" => {
                let path = values
                    .next()
                    .filter(|path| !path.is_empty() && !path.starts_with("--"))
                    .ok_or_else(|| format!("{value} requires an explicit directory"))?;
                match value.as_str() {
                    "--app-dir" => {
                        if app_dir.replace(PathBuf::from(path)).is_some() {
                            return Err("--app-dir may only be provided once".into());
                        }
                    }
                    "--pack-dir" => set_task(&mut task, Task::Pack(PathBuf::from(path)))?,
                    _ => set_task(&mut task, Task::Index(PathBuf::from(path)))?,
                }
            }
            "--embed-missing" => set_task(&mut task, Task::Embed { limit: DEFAULT_EMBED_LIMIT })?,
            "--limit" => {
                let n = values
                    .next()
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .ok_or("--limit requires a positive whole number")?;
                if limit.replace(n).is_some() {
                    return Err("--limit may only be provided once".into());
                }
            }
            "--apply" | "--dry-run" => {
                if selected_mode.is_some() {
                    return Err("Choose exactly one of --apply or --dry-run".into());
                }
                selected_mode = Some(if value == "--apply" {
                    ImportMode::Apply
                } else {
                    ImportMode::DryRun
                });
            }
            _ => return Err(format!("Unknown argument: {value}")),
        }
    }
    let mut task = task.ok_or("One of --pack-dir, --index-dir or --embed-missing is required")?;
    match (&mut task, limit) {
        (Task::Embed { limit: slot }, Some(n)) => *slot = n,
        (Task::Embed { .. }, None) => {}
        (_, Some(_)) => return Err("--limit only applies to --embed-missing".into()),
        (_, None) => {}
    }
    Ok(Some(Args {
        app_dir: app_dir.ok_or("--app-dir is required")?,
        task,
        mode: selected_mode.unwrap_or(ImportMode::DryRun),
    }))
}

fn print_report<T: serde::Serialize>(result: Result<T, String>, what: &str) -> ExitCode {
    match result {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Cannot encode {what} report: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("{what} failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match &args.task {
        Task::Pack(pack_dir) => print_report(import_pack(&args.app_dir, pack_dir, args.mode), "Knowledge import"),
        Task::Index(folder) => print_report(index_folder(&args.app_dir, folder, args.mode), "Folder indexing"),
        Task::Embed { limit } => {
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => {
                    eprintln!("Cannot start the async runtime: {error}");
                    return ExitCode::FAILURE;
                }
            };
            print_report(runtime.block_on(embed_missing(&args.app_dir, *limit, args.mode)), "Embedding backfill")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<Args>, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn explicit_directories_are_required_and_dry_run_is_default() {
        assert!(parse(&[]).is_err());
        let args = parse(&["--app-dir", "/fixtures/app", "--pack-dir", "/fixtures/pack"]).unwrap().unwrap();
        assert_eq!(args.mode, ImportMode::DryRun);
        assert_eq!(args.task, Task::Pack(PathBuf::from("/fixtures/pack")));
        assert!(parse(&["--app-dir", "--apply"]).is_err());
        assert!(parse(&["--app-dir", "/fixtures/app"]).is_err(), "a task is required");
    }

    #[test]
    fn apply_must_be_unambiguous() {
        let args = parse(&["--app-dir", "/fixtures/app", "--pack-dir", "/fixtures/pack", "--apply"]).unwrap().unwrap();
        assert_eq!(args.mode, ImportMode::Apply);
        assert!(parse(&["--apply", "--dry-run"]).is_err());
    }

    #[test]
    fn exactly_one_task_and_limit_only_for_embedding() {
        let index = parse(&["--app-dir", "/a", "--index-dir", "/docs", "--apply"]).unwrap().unwrap();
        assert_eq!(index.task, Task::Index(PathBuf::from("/docs")));
        let embed = parse(&["--app-dir", "/a", "--embed-missing", "--limit", "50"]).unwrap().unwrap();
        assert_eq!(embed.task, Task::Embed { limit: 50 });
        assert_eq!(embed.mode, ImportMode::DryRun);
        let all = parse(&["--app-dir", "/a", "--embed-missing"]).unwrap().unwrap();
        assert_eq!(all.task, Task::Embed { limit: DEFAULT_EMBED_LIMIT });
        assert!(parse(&["--app-dir", "/a", "--pack-dir", "/p", "--index-dir", "/d"]).is_err());
        assert!(parse(&["--app-dir", "/a", "--index-dir", "/d", "--limit", "5"]).is_err());
        assert!(parse(&["--app-dir", "/a", "--embed-missing", "--limit", "0"]).is_err());
        assert!(parse(&["--app-dir", "/a", "--embed-missing", "--limit", "many"]).is_err());
    }
}
