use std::net::SocketAddr;

use clap::{Parser, Subcommand};
use opc_api::config::AppConfig;
use opc_api::state::AppState;
use opc_api::build_router;
use opc_core::{
    spawn_agent_worker, spawn_scheduler, spawn_telegram_inbound, spawn_zalo_bot_inbound,
    InboundContext, SchedulerContext, WorkerContext,
};
use opc_db::{bootstrap_founder, connect, seed_defaults};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "opc-api", about = "AI-OPC Company OS Rust Backend")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start HTTP + WebSocket server and AgentWorker (default)
    Serve,
    /// Run database migrations
    Migrate,
    /// Seed default departments, tools, and AI-COO agent
    Seed,
    /// Create initial Founder account if missing
    BootstrapFounder {
        #[arg(long)]
        email: Option<String>,
        #[arg(long)]
        password: Option<String>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,tower_http=info")),
        )
        .init();

    let cli = Cli::parse();
    let config = AppConfig::from_env().map_err(|e| anyhow::anyhow!(e))?;
    let repos = connect(&config.db_provider, &config.database_url).await?;

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Migrate => {
            tracing::info!("Migrations completed for {}", config.db_provider);
        }
        Commands::Seed => {
            seed_defaults(&repos).await?;
            tracing::info!("Seeded default departments, tools, and AI-COO");
        }
        Commands::BootstrapFounder { email, password } => {
            let em = email.as_deref().unwrap_or(&config.founder_email);
            let pw = password.as_deref().unwrap_or(&config.founder_password);
            let f = bootstrap_founder(&repos, em, pw).await?;
            tracing::info!("Founder ensured: {}", f.email);
        }
        Commands::Serve => {
            seed_defaults(&repos).await?;
            let founder =
                bootstrap_founder(&repos, &config.founder_email, &config.founder_password).await?;
            tracing::info!("Founder account ready: {}", founder.email);

            let state = AppState::new(config.clone(), repos.clone()).await;
            let cancel = CancellationToken::new();

            spawn_agent_worker(
                WorkerContext {
                    repos: repos.clone(),
                    events: state.events.clone(),
                    gateway: state.gateway.clone(),
                    llm_cfg: state.llm_cfg.clone(),
                    poll_ms: config.agent_worker_poll_ms,
                    max_concurrency: 4,
                },
                cancel.clone(),
            );

            spawn_scheduler(
                SchedulerContext {
                    repos: repos.clone(),
                    events: state.events.clone(),
                    notifier: state.notifier.clone(),
                    notification_prefs: state.notification_prefs.clone(),
                    blocked_task_alert_minutes: config.blocked_task_alert_minutes,
                    sla_task_running_minutes: config.sla_task_running_minutes,
                    sla_decision_pending_minutes: config.sla_decision_pending_minutes,
                },
                cancel.clone(),
            );

            let inbound_ctx = InboundContext {
                repos: repos.clone(),
                events: state.events.clone(),
                gateway: state.gateway.clone(),
                llm_cfg: state.llm_cfg.clone(),
                notifier: state.notifier.clone(),
                notification_prefs: state.notification_prefs.clone(),
                exports_dir: config.exports_dir.clone(),
                founder_email: founder.email.clone(),
            };
            spawn_telegram_inbound(inbound_ctx.clone(), cancel.clone());
            spawn_zalo_bot_inbound(inbound_ctx, cancel.clone());

            let app = build_router(state);
            let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
            tracing::info!(
                "[AI-OPC Core Rust] Listening on http://{addr} (db: {}) — WS at /ws",
                config.db_provider
            );

            let listener = tokio::net::TcpListener::bind(addr).await?;
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = tokio::signal::ctrl_c().await;
                    tracing::info!("Ctrl+C received, shutting down...");
                    cancel.cancel();
                })
                .await?;
        }
    }

    Ok(())
}
