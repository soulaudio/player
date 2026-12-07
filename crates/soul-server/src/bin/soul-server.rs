//! `soul-server` CLI: config-driven remote source server + user management.

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};

use soul_server::auth::signer::Signer;
use soul_server::command::{AdminCommand, CommandOutput, Ctx};
use soul_server::config;
use soul_server::domain::service::Services;
use soul_server::media::FsMedia;
use soul_server::proto::native::{self, AppState};
use soul_server::roots::RootsPort;
use soul_server::store::FileUsers;
use soul_server::swappable::SwappableIndex;

/// Default access-token lifetime, in seconds (one hour).
const ACCESS_TTL_SECS: u64 = 3600;

#[derive(Parser)]
#[command(name = "soul-server", about = "Soul Audio remote source server")]
struct Cli {
    /// Path to the server's TOML config file.
    #[arg(long, global = true, default_value = "soul-server.toml")]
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

async fn run_serve(config_path: &std::path::Path) -> anyhow::Result<()> {
    let cfg = config::load(config_path)?;
    // The managed roots store is authoritative: seeded from `cfg.roots` only
    // when the store file is absent, so an unmodified deployment scans
    // exactly the configured roots, but a store that already exists (prior
    // roots-add/roots-remove edits) is never clobbered by the config.
    let roots_path = roots_store_path(&cfg);
    let seeded_from_config = !roots_path.exists();
    let roots = Arc::new(soul_server::roots::RootsStore::open(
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
    // Persist the library identity durably under `state_dir` so each root's
    // `source_uid` + uids survive a restart (a remote client's playlist refs stay
    // valid), instead of minting a fresh namespace every launch.
    let index = SwappableIndex::scan_with_state(roots.list(), &cfg.state_dir())?;
    let media = FsMedia;
    let users = FileUsers::open(&cfg.db)?;
    let services = Arc::new(Services {
        index,
        media,
        users,
    });

    let issuer = cfg.issuer();
    // The signing key lives next to the user db: both are the server's
    // persisted identity, and neither needs its own config knob yet.
    let signer_dir = cfg.db.parent().map_or_else(
        || std::path::PathBuf::from("."),
        std::path::Path::to_path_buf,
    );
    let signer = Arc::new(Signer::load_or_create(&signer_dir, issuer.clone())?);

    let state = AppState::new(services, signer, issuer, ACCESS_TTL_SECS, roots);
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
    let roots = soul_server::roots::RootsStore::open(&roots_store_path(&cfg), &cfg.roots)?;
    let ctx = Ctx {
        users: &users,
        actor: soul_server::command::Actor::Operator,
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
        CommandOutput::Status {
            version,
            user_count,
            root_count,
            metrics,
        } => {
            println!("soul-server {version}");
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
fn caps_csv(caps: &[soul_server::capability::Capability]) -> String {
    caps.iter().map(|c| c.scope()).collect::<Vec<_>>().join(",")
}
