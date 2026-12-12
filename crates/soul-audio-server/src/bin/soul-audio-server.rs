//! `soul-audio-server` CLI: config-driven remote source server + user management.

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};

use soul_audio_server::auth::signer::Signer;
use soul_audio_server::command::{AdminCommand, CommandOutput, Ctx};
use soul_audio_server::config;
use soul_audio_server::domain::service::Services;
use soul_audio_server::media::FsMedia;
use soul_audio_server::proto::native::{self, AppState};
use soul_audio_server::roots::RootsPort;
use soul_audio_server::store::FileUsers;
use soul_audio_server::swappable::SwappableIndex;

/// Default access-token lifetime, in seconds (one hour).
const ACCESS_TTL_SECS: u64 = 3600;

#[derive(Parser)]
#[command(
    name = "soul-audio-server",
    about = "Soul Audio Server: a self-hostable remote source server"
)]
struct Cli {
    /// Path to the server's TOML config file.
    #[arg(long, global = true, default_value = "soul-audio-server.toml")]
    config: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the HTTP server.
    Serve,
    /// Administer the server (users and capabilities; more in later phases).
    Admin {
        #[command(subcommand)]
        cmd: AdminCommand,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Serve => run_serve(&cli.config).await,
        Command::Admin { cmd } => run_admin(&cli.config, cmd),
    }
}

/// Where the managed roots store lives: next to the user db, mirroring the
/// signing key's and `state_dir`'s defaults.
fn roots_store_path(cfg: &config::Config) -> PathBuf {
    cfg.db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("roots.json")
}

/// Install a stdout log subscriber for the running server so `docker logs`
/// (and journald/systemd) see request/startup lines. Honors `RUST_LOG`
/// (e.g. `RUST_LOG=soul_audio_server=debug`), defaulting to `info`. Only the `serve`
/// path installs it; the `admin` CLI keeps clean stdout for its rendered output.
fn init_tracing() {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    fmt().with_env_filter(filter).init();
}

/// Container first-run convenience: when the user store is still empty, seed an
/// admin from `SOUL_ADMIN_USER` + `SOUL_ADMIN_PASSWORD` (both must be set and
/// non-empty) so a fresh `docker run` is immediately usable. Once any user
/// exists the variables are ignored, so this never overrides a configured
/// store. The password reaches this process via the environment by deliberate
/// choice for unattended deploys; rotate it in the UI after first login.
fn bootstrap_admin_from_env(users: &FileUsers) -> anyhow::Result<()> {
    let (Ok(name), Ok(password)) = (
        std::env::var("SOUL_ADMIN_USER"),
        std::env::var("SOUL_ADMIN_PASSWORD"),
    ) else {
        return Ok(());
    };
    if name.is_empty() || password.is_empty() {
        return Ok(());
    }
    if soul_audio_server::command::bootstrap_admin_if_empty(users, &name, &password)? {
        tracing::info!(user = %name, "seeded admin from SOUL_ADMIN_USER/SOUL_ADMIN_PASSWORD");
    }
    Ok(())
}

async fn run_serve(config_path: &std::path::Path) -> anyhow::Result<()> {
    init_tracing();
    let mut cfg = config::load(config_path)?;
    // Behind a reverse proxy the public origin differs from `bind`, and the
    // OAuth discovery document must advertise it. Let a container set it from the
    // environment instead of having to mount a custom config just for this one
    // field; a value in the config file is the fallback.
    if let Ok(url) = std::env::var("SOUL_PUBLIC_URL")
        && !url.is_empty()
    {
        cfg.public_url = Some(url);
    }
    // Enabling + guarding the Prometheus /metrics endpoint from the environment,
    // so a container can turn it on without a custom config. Env wins over file.
    if let Ok(token) = std::env::var("SOUL_METRICS_TOKEN")
        && !token.is_empty()
    {
        cfg.metrics_token = Some(token);
    }
    // The managed roots store is authoritative: seeded from `cfg.roots` only
    // when the store file is absent, so an unmodified deployment scans
    // exactly the configured roots, but a store that already exists (prior
    // roots-add/roots-remove edits) is never clobbered by the config.
    let roots_path = roots_store_path(&cfg);
    let seeded_from_config = !roots_path.exists();
    let roots = Arc::new(soul_audio_server::roots::RootsStore::open(
        &roots_path,
        &cfg.roots,
    )?);
    tracing::info!(
        source = if seeded_from_config {
            "config seed (no existing roots.json)"
        } else {
            "existing roots.json"
        },
        root_count = roots.list().len(),
        "loaded library roots"
    );
    // Start with an EMPTY index so the server binds and answers immediately, then
    // scan the library in the background and swap the full catalog in when done.
    // On a cold first run over a large collection this is the difference between
    // "up in a moment (`/readyz` 503 until the scan finishes)" and "unreachable
    // for minutes". `state_dir` keeps each root's `source_uid` stable across
    // restarts (a remote client's playlist refs stay valid).
    let index = SwappableIndex::empty_with_state(&cfg.state_dir())?;
    let media = FsMedia;
    let users = FileUsers::open(&cfg.db)?;
    bootstrap_admin_from_env(&users)?;
    let services = Arc::new(Services {
        index,
        media,
        users,
    });

    // Background initial scan: rescans from the authoritative roots store and
    // atomically swaps the result in, then flips `scan_ready` so `/readyz` returns
    // 200. Runs on the blocking pool (scanning is CPU/IO-heavy). A warm restart
    // reuses the persisted scan state, so the full library is back within seconds.
    let scan_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let services = services.clone();
        let roots = roots.clone();
        let ready = scan_ready.clone();
        tokio::spawn(async move {
            let outcome =
                tokio::task::spawn_blocking(move || services.index.rescan(roots.as_ref())).await;
            match outcome {
                Ok(Ok(version)) => {
                    tracing::info!(version = version.0, "initial library scan complete");
                }
                Ok(Err(e)) => tracing::error!(error = %e, "initial library scan failed"),
                Err(e) => tracing::error!(error = %e, "initial library scan task panicked"),
            }
            ready.store(true, std::sync::atomic::Ordering::Release);
        });
    }

    let issuer = cfg.issuer();
    // The signing key lives next to the user db: both are the server's
    // persisted identity, and neither needs its own config knob yet.
    let signer_dir = cfg.db.parent().map_or_else(
        || std::path::PathBuf::from("."),
        std::path::Path::to_path_buf,
    );
    let signer = Arc::new(Signer::load_or_create(&signer_dir, issuer.clone())?);

    let mut state = AppState::new(services, signer, issuer, ACCESS_TTL_SECS, roots);
    state.metrics_token = cfg.metrics_token.as_deref().map(Arc::from);
    if state.metrics_token.is_some() {
        tracing::info!("Prometheus /metrics endpoint enabled (bearer-guarded)");
    }
    state.scan_ready = scan_ready;
    native::serve(&cfg.bind, state).await
}

/// Run a single admin command against the user store. The local operator has
/// full authority, so no capability gate applies on the CLI path.
fn run_admin(config_path: &std::path::Path, cmd: AdminCommand) -> anyhow::Result<()> {
    let cfg = config::load(config_path)?;
    let users = FileUsers::open(&cfg.db)?;
    // The CLI operator has no live index to rescan (`rescan: None`), but it
    // does mutate the same durable roots store the running server reads, so
    // `roots-add`/`roots-remove` persist here and take effect on the
    // server's next start or rescan.
    let roots = soul_audio_server::roots::RootsStore::open(&roots_store_path(&cfg), &cfg.roots)?;
    let ctx = Ctx {
        users: &users,
        actor: soul_audio_server::command::Actor::Operator,
        rescan: None,
        roots: Some(&roots),
        metrics: None,
    };
    // clap left the password fields empty (they are `#[arg(skip)]`, never on
    // argv); fill them here from a hidden prompt or piped stdin so a secret
    // never appears in `ps auxww` or shell history.
    let cmd = match cmd {
        AdminCommand::UserAdd { name, caps, .. } => AdminCommand::UserAdd {
            name,
            caps,
            password: read_secret("Password: ")?,
        },
        AdminCommand::UserPasswd { id, .. } => AdminCommand::UserPasswd {
            id,
            new_password: read_secret("New password: ")?,
        },
        other => other,
    };
    match cmd.run(&ctx) {
        Ok(output) => {
            render(&output);
            Ok(())
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

/// Read a secret without echoing it to the terminal or exposing it on the
/// command line. Prompts (hidden) when stdin is a TTY; otherwise reads one
/// line from piped stdin (for scripting: `... < pwfile`).
fn read_secret(prompt: &str) -> anyhow::Result<String> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        Ok(rpassword::prompt_password(prompt)?)
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line.trim_end_matches(['\n', '\r']).to_string())
    }
}

/// Render a command's output as plain text for the terminal.
fn render(output: &CommandOutput) {
    match output {
        CommandOutput::UserCreated { id, name, caps } => {
            println!("created user '{name}' (id {id}) caps: {}", caps_csv(caps));
        }
        CommandOutput::Users { users } => {
            for u in users {
                println!("{}\t{}\t{}", u.id, u.name, caps_csv(&u.caps));
            }
        }
        CommandOutput::Done => println!("ok"),
        CommandOutput::Rescanned { index_version } => {
            println!("rescanned; now serving index version {index_version}");
        }
        CommandOutput::Roots { roots } => {
            for root in roots {
                println!("{}", root.display());
            }
        }
        CommandOutput::Uploaded {
            path,
            index_version,
        } => match index_version {
            Some(v) => println!("uploaded {} (index version {v})", path.display()),
            None => println!(
                "uploaded {} (restart or rescan to index it)",
                path.display()
            ),
        },
        CommandOutput::Removed {
            removed,
            index_version,
        } => match index_version {
            Some(v) => println!("removed {removed} file(s) (index version {v})"),
            None => println!("removed {removed} file(s) (restart or rescan to update the index)"),
        },
        CommandOutput::Status {
            version,
            user_count,
            root_count,
            metrics,
        } => {
            println!("soul-audio-server {version}");
            println!("users: {user_count}");
            match root_count {
                Some(n) => println!("roots: {n}"),
                None => println!("roots: unavailable"),
            }
            match metrics {
                Some(m) => {
                    println!("uptime: {}s", m.uptime_secs);
                    println!("v0 requests: {}", m.v0_requests);
                    println!("bytes served: {}", m.bytes_served);
                }
                None => println!("metrics: unavailable (not a running server)"),
            }
        }
    }
}

/// Join capability scope strings for display.
fn caps_csv(caps: &[soul_audio_server::capability::Capability]) -> String {
    caps.iter().map(|c| c.scope()).collect::<Vec<_>>().join(",")
}
