mod service;

use std::{path::PathBuf, process::ExitCode, sync::Arc, time::Duration};

use ai_knowledge::{KnowledgeEngine, ProjectHealth, run_server};
use clap::{Parser, Subcommand};
use service::Action;
use tracing_subscriber::{EnvFilter, fmt};

#[derive(Debug, Parser)]
#[command(
    name = "ai_knowledge",
    version,
    about = "Local-first knowledge server for humans and AI agents"
)]
struct Cli {
    /// Root data directory containing config.yaml and projects
    #[arg(
        long,
        env = "AI_KNOWLEDGE_DIR",
        default_value = "./data",
        global = true
    )]
    data_dir: PathBuf,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the HTTP server (Web UI + REST API)
    Serve {
        /// Override server.host from config.yaml
        #[arg(long)]
        host: Option<String>,

        /// Override server.port from config.yaml
        #[arg(long)]
        port: Option<u16>,
    },
    /// Initialize <data_dir> and default config.yaml (idempotent)
    Init,
    /// Inspect discovered projects, subprojects, document counts, and health diagnostics
    Status {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Start the installed service, now and at every login
    Start,
    /// Stop the installed service, and no longer start it at login
    Stop,
    /// Stop the installed service and start it again
    Restart,
    /// Show the last messages of the installed service
    Logs {
        /// Keep showing new messages
        #[arg(short, long)]
        follow: bool,
    },
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("ai_knowledge=info,tower_http=info"));
    let _ = fmt().with_env_filter(filter).try_init();
}

/// How long a scan that is still running may take after the server has stopped.
const EXIT_WAIT: Duration = Duration::from_millis(500);

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let code = runtime.block_on(run());
    // Dropping the runtime would wait for a scan, which can wait for a locked database. A scan
    // that is cut off is repeated at the next start.
    runtime.shutdown_timeout(EXIT_WAIT);
    code
}

async fn run() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();

    let result = match cli.command.unwrap_or(Commands::Serve {
        host: None,
        port: None,
    }) {
        Commands::Init => run_init(cli.data_dir),
        Commands::Status { json } => run_status(cli.data_dir, json).await,
        Commands::Serve { host, port } => run_serve(cli.data_dir, host, port).await,
        Commands::Start => service::run(Action::Start),
        Commands::Stop => service::run(Action::Stop),
        Commands::Restart => service::run(Action::Restart),
        Commands::Logs { follow } => service::run(Action::Logs { follow }),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(err.exit_code() as u8)
        }
    }
}

fn run_init(data_dir: PathBuf) -> ai_knowledge::Result<()> {
    let (engine, is_new) = KnowledgeEngine::open(data_dir)?;
    let cfg_path = engine.data_dir().join("config.yaml");
    if is_new {
        println!("Initialized default config at {}", cfg_path.display());
    } else {
        println!("Valid config already exists at {}", cfg_path.display());
    }
    Ok(())
}

async fn run_status(data_dir: PathBuf, as_json: bool) -> ai_knowledge::Result<()> {
    let (engine, is_new) = KnowledgeEngine::open(data_dir)?;
    let summaries = engine.list_project_summaries().await;

    if as_json {
        let payload = serde_json::json!({
            "data_dir": engine.data_dir().display().to_string(),
            "config_created": is_new,
            "projects": summaries,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).expect("serialize status JSON")
        );
        return Ok(());
    }

    println!("Data directory: {}", engine.data_dir().display());
    if is_new {
        println!("(Created default config.yaml)");
    }
    if summaries.is_empty() {
        println!("No projects discovered.");
        return Ok(());
    }

    for p in summaries {
        let label = match p.health {
            ProjectHealth::Healthy => "OK",
            ProjectHealth::Warning => "WARNING",
            ProjectHealth::Error => "ERROR",
        };
        println!(
            "\n[{}] {} ({}) — {} subproject(s), {} document(s)",
            label,
            p.name,
            p.slug,
            p.subprojects.len(),
            p.document_count
        );
        for issue in &p.issues {
            println!(
                "  - [{}] {} ({}): {}",
                issue.severity.as_str().to_uppercase(),
                issue.code.as_str(),
                issue.target_path,
                issue.message
            );
            if let Some(hint) = &issue.hint {
                println!("    Hint: {hint}");
            }
        }
    }

    Ok(())
}

async fn run_serve(
    data_dir: PathBuf,
    host_override: Option<String>,
    port_override: Option<u16>,
) -> ai_knowledge::Result<()> {
    let (engine, is_new) = KnowledgeEngine::open(data_dir)?;
    if is_new {
        tracing::info!(
            path = %engine.data_dir().join("config.yaml").display(),
            "created default root config.yaml"
        );
    }

    let cfg = engine.root_config().await;
    let host = host_override.unwrap_or(cfg.server.host);
    let port = port_override.unwrap_or(cfg.server.port);

    run_server(Arc::new(engine), &host, port).await
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn data_dir_comes_from_the_flag_then_the_environment_then_the_default() {
        let command = Cli::command();
        let arg = command
            .get_arguments()
            .find(|arg| arg.get_id() == "data_dir")
            .unwrap();
        assert_eq!(arg.get_env().unwrap(), "AI_KNOWLEDGE_DIR");
        assert_eq!(arg.get_default_values(), ["./data"]);

        for args in [
            ["ai_knowledge", "--data-dir", "/x", "status"],
            ["ai_knowledge", "status", "--data-dir", "/x"],
        ] {
            assert_eq!(Cli::parse_from(args).data_dir, PathBuf::from("/x"));
        }
    }

    #[test]
    fn subcommands_and_overrides_are_parsed() {
        assert!(Cli::parse_from(["ai_knowledge"]).command.is_none());
        let serve = Cli::parse_from([
            "ai_knowledge",
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "1",
        ]);
        assert!(matches!(
            serve.command,
            Some(Commands::Serve { host: Some(host), port: Some(1) }) if host == "127.0.0.1"
        ));
        let status = Cli::parse_from(["ai_knowledge", "status", "--json"]);
        assert!(matches!(
            status.command,
            Some(Commands::Status { json: true })
        ));
        for (follow, args) in [
            (false, &["ai_knowledge", "logs"][..]),
            (true, &["ai_knowledge", "logs", "-f"][..]),
        ] {
            assert!(matches!(
                Cli::parse_from(args).command,
                Some(Commands::Logs { follow: f }) if f == follow
            ));
        }
    }

    #[test]
    fn init_can_run_twice_but_refuses_an_invalid_config() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        run_init(data_dir.clone()).unwrap();
        run_init(data_dir.clone()).unwrap();

        let file = data_dir.join("config.yaml");
        std::fs::write(&file, "server:\n  port: 0\n").unwrap();
        let err = run_init(data_dir).unwrap_err();
        assert!(err.to_string().contains("config.yaml"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "server:\n  port: 0\n"
        );
    }
}
