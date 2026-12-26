use std::{path::PathBuf, process::ExitCode, sync::Arc};

use ai_knowledge::{KnowledgeEngine, ProjectHealth, run_server};
use clap::{Parser, Subcommand};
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
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("ai_knowledge=info,tower_http=info"));
    let _ = fmt().with_env_filter(filter).try_init();
}

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();

    let result = match cli.command.unwrap_or(Commands::Serve {
        host: None,
        port: None,
    }) {
        Commands::Init => run_init(cli.data_dir),
        Commands::Status { json } => run_status(cli.data_dir, json).await,
        Commands::Serve { host, port } => run_serve(cli.data_dir, host, port).await,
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
            println!("    Hint: {}", issue.manual_hint);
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
