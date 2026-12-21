//! The cloud server binary: reads the config from the environment, prepares the database and serves.
//!
//! ```text
//! cloud-server [serve]      serve (the default)
//! cloud-server healthcheck  GET /healthz on this server; exit 0 when it answers 200, otherwise 1 (ADR 0040)
//! cloud-server reset-password <email-or-username>
//!                           set a temporary password and print it once; exit 1 when it cannot (ADR 0049)
//! cloud-server rebuild-totals [<email-or-username>]
//!                           recompute the daily totals of every user, or of one, from the sessions; exit 1 when
//!                           it cannot (ADR 0055, 0074)
//! ```
//!
//! The variables are listed in `cloud_server::config`. `RUST_LOG` sets the log filter; the default is `info`.
//!
//! The hidden command `convert-picture` is the picture conversion worker that the server starts as its own child
//! (`cloud_server::pictures::worker`). It is not in the usage text. It runs before anything else: no Tokio runtime,
//! no log subscriber, no config and no environment variable; it reads stdin and writes stdout only.

use std::{env, ffi::OsString, num::NonZeroUsize, process::ExitCode, sync::Arc, time::Duration};

use anyhow::Context;
use cloud_server::{
    AppState, Config, Embedded, Hasher, LocalBlobStore, app,
    config::{self, bind_from_env},
    db, healthcheck, pictures, reset_password, rollup, server, warn_about_config,
};
use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;
use tracing_subscriber::{EnvFilter, filter::LevelFilter};

const USAGE: &str = "usage: cloud-server [serve | healthcheck | reset-password <email-or-username> | \
                     rebuild-totals [<email-or-username>]]";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Serve,
    Healthcheck,
    ResetPassword(String),
    /// All users, or the one named.
    RebuildTotals(Option<String>),
    /// The picture conversion worker: hidden, started by the server itself.
    ConvertPicture,
}

/// Reads the command line without the program name. The error is the text for stderr.
fn parse_command(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let command = match args.next() {
        None => return Ok(Command::Serve),
        Some(arg) if arg == "serve" => Command::Serve,
        Some(arg) if arg == "healthcheck" => Command::Healthcheck,
        Some(arg) if arg == pictures::worker::COMMAND => Command::ConvertPicture,
        Some(arg) if arg == "reset-password" => match args.next() {
            Some(who) => match who.into_string() {
                Ok(who) if !who.trim().is_empty() => Command::ResetPassword(who),
                _ => {
                    return Err(format!(
                        "cloud-server: reset-password needs an email or a username\n{USAGE}"
                    ));
                }
            },
            None => {
                return Err(format!(
                    "cloud-server: reset-password needs an email or a username\n{USAGE}"
                ));
            }
        },
        Some(arg) if arg == "rebuild-totals" => match args.next() {
            None => Command::RebuildTotals(None),
            Some(who) => match who.into_string() {
                Ok(who) if !who.trim().is_empty() => Command::RebuildTotals(Some(who)),
                _ => {
                    return Err(format!(
                        "cloud-server: rebuild-totals takes an email or a username, or nothing\n{USAGE}"
                    ));
                }
            },
        },
        Some(arg) => {
            return Err(format!("cloud-server: unknown command {arg:?}\n{USAGE}"));
        }
    };
    match args.next() {
        None => Ok(command),
        Some(arg) => Err(format!(
            "cloud-server: unexpected argument {arg:?}\n{USAGE}"
        )),
    }
}

fn main() -> anyhow::Result<ExitCode> {
    let command = match parse_command(env::args_os().skip(1)) {
        // The worker first, on this thread: no runtime, no config, no log (see the module docs).
        Ok(Command::ConvertPicture) => return Ok(pictures::worker::run_child()),
        Ok(command) => command,
        Err(usage) => {
            eprintln!("{usage}");
            return Ok(ExitCode::from(2));
        }
    };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the Tokio runtime")?
        .block_on(run(command))
}

async fn run(command: Command) -> anyhow::Result<ExitCode> {
    match command {
        Command::Serve => {
            serve().await?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Healthcheck => Ok(run_healthcheck().await),
        Command::ResetPassword(who) => Ok(run_reset_password(&who).await),
        Command::RebuildTotals(who) => Ok(run_rebuild_totals(who.as_deref()).await),
        Command::ConvertPicture => Ok(pictures::worker::run_child()),
    }
}

/// The Docker `HEALTHCHECK`. It reads `GTT_BIND` only: no database URL, no secret files. One line on stderr when
/// the server is not healthy, nothing otherwise.
async fn run_healthcheck() -> ExitCode {
    let result = match bind_from_env() {
        Ok(bind) => healthcheck::check(bind, healthcheck::TIMEOUT)
            .await
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("healthcheck failed: {message}");
            ExitCode::FAILURE
        }
    }
}

/// `reset-password` (ADR 0049). It installs no log subscriber, so nothing it does reaches a log; the temporary
/// password goes to stdout once, every other line to stderr.
async fn run_reset_password(who: &str) -> ExitCode {
    let result = async {
        let options = config::database_from_env().context("invalid configuration")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await
            .context("cannot connect to the database")?;
        // One hash at a time is enough for one command.
        let hasher = Hasher::new(NonZeroUsize::MIN)?;
        let result = reset_password::reset(&pool, &hasher, who).await;
        pool.close().await;
        anyhow::Ok(result)
    }
    .await;
    match result {
        Ok(Ok(reset)) => {
            print!("{}", reset_password::report(&reset));
            ExitCode::SUCCESS
        }
        Ok(Err(error)) => {
            eprintln!("reset-password: {error}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("reset-password: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// `rebuild-totals` (ADR 0055, 0074). Like `reset-password`: the database URL only, no log subscriber, no audit row.
/// The counts go to stdout, an error to stderr.
async fn run_rebuild_totals(who: Option<&str>) -> ExitCode {
    let result = async {
        let options = config::database_from_env().context("invalid configuration")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await
            .context("cannot connect to the database")?;
        let result = rollup::rebuild(&pool, who).await;
        pool.close().await;
        anyhow::Ok(result)
    }
    .await;
    match result {
        Ok(Ok(rebuilt)) => {
            print!("{}", rollup::report(&rebuilt));
            ExitCode::SUCCESS
        }
        Ok(Err(error)) => {
            eprintln!("rebuild-totals: {error}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("rebuild-totals: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> anyhow::Result<()> {
    // JSON lines on stdout.
    let filter = EnvFilter::builder()
        .with_default_directive(LevelFilter::INFO.into())
        .from_env()
        .context("invalid RUST_LOG")?;
    tracing_subscriber::fmt()
        .json()
        .with_span_list(false)
        .with_env_filter(filter)
        .init();

    let config = Config::from_env().context("invalid configuration")?;

    warn_about_config(&config);

    // The data volume, before the database: a wrong mount stops the server at once (ADR 0061).
    let blobs = LocalBlobStore::open(&config.data_dir).await?;
    // The SGDB image cache's folders (ADR 0084), with or without a key: its eviction and sweep run either way.
    cloud_server::sgdb_images::ImageFiles::open(&config.data_dir).await?;
    tracing::info!(path = %config.data_dir.display(), "the data volume is ready");

    // Makes the dummy hash, which takes one hash's time.
    let hasher = Arc::new(Hasher::new(config.hash_concurrency)?);

    let pool = db::pool(&config);
    db::prepare(&pool, &config, &hasher).await?;

    let listener = TcpListener::bind(config.bind)
        .await
        .with_context(|| format!("cannot listen on {}", config.bind))?;
    tracing::info!(address = %listener.local_addr()?, "listening");

    let options = server::Options::new(config.max_connections.get());
    let sgdb_client = config
        .sgdb_api_key
        .as_ref()
        .map(|key| cloud_server::sgdb_proxy::client(key.expose()))
        .transpose()
        .context("cannot build the SteamGridDB client")?;
    let mut state = AppState::new(pool.clone(), config, hasher, Embedded, Arc::new(blobs));
    if let Some(client) = sgdb_client {
        // ADR 0046: search and game lookup for users without a key of their own.
        tracing::info!("the SteamGridDB proxy is on");
        state = state.with_sgdb(Arc::new(client));
    }
    // Prunes the rate limit state every minute (ADR 0039) and deletes expired grace rows and codes every 10 minutes
    // (ADR 0043); ends with the server.
    // Also the presence listener and the stale job (ADR 0075).
    let housekeeping = state.spawn_housekeeping();
    // Every presence stream ends when the shutdown starts: a stream never finishes on its own, and the drain waits
    // for open requests (ADR 0075).
    let presence = state.presence().clone();
    let shutdown = async move {
        shutdown_signal().await;
        presence.shutdown();
    };
    // The timeouts, the connection cap and the graceful shutdown (ADR 0042). The peer address feeds the client IP
    // (`cloud_server::request_context`).
    server::serve(listener, app(state), options, shutdown).await;

    housekeeping.abort();
    pool.close().await;
    tracing::info!("stopped");
    Ok(())
}

/// Completes on Ctrl-C, or on SIGTERM (which is what `docker stop` sends).
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("cannot install the Ctrl-C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("cannot install the SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, String> {
        parse_command(args.iter().map(OsString::from))
    }

    #[test]
    fn no_argument_or_serve_serves() {
        assert_eq!(parse(&[]), Ok(Command::Serve));
        assert_eq!(parse(&["serve"]), Ok(Command::Serve));
    }

    #[test]
    fn healthcheck_is_a_command() {
        assert_eq!(parse(&["healthcheck"]), Ok(Command::Healthcheck));
    }

    #[test]
    fn the_picture_worker_is_a_hidden_command_without_arguments() {
        assert_eq!(parse(&["convert-picture"]), Ok(Command::ConvertPicture));
        assert!(!USAGE.contains("convert-picture"));
        let text = parse(&["convert-picture", "x"]).unwrap_err();
        assert!(text.contains(USAGE), "{text}");
    }

    #[test]
    fn reset_password_takes_exactly_one_name() {
        assert_eq!(
            parse(&["reset-password", "admin@example.com"]),
            Ok(Command::ResetPassword("admin@example.com".to_owned()))
        );
        assert_eq!(
            parse(&["reset-password", "Admin"]),
            Ok(Command::ResetPassword("Admin".to_owned()))
        );
        for args in [
            &["reset-password"][..],
            &["reset-password", ""],
            &["reset-password", "  "],
            &["reset-password", "a", "b"],
            &["Reset-Password", "a"],
        ] {
            let text = parse(args).unwrap_err();
            assert!(text.contains(USAGE), "{args:?}: {text}");
        }
    }

    #[test]
    fn rebuild_totals_takes_at_most_one_name() {
        assert_eq!(parse(&["rebuild-totals"]), Ok(Command::RebuildTotals(None)));
        assert_eq!(
            parse(&["rebuild-totals", "alice"]),
            Ok(Command::RebuildTotals(Some("alice".to_owned())))
        );
        for args in [
            &["rebuild-totals", ""][..],
            &["rebuild-totals", " "],
            &["rebuild-totals", "a", "b"],
        ] {
            let text = parse(args).unwrap_err();
            assert!(text.contains(USAGE), "{args:?}: {text}");
        }
    }

    #[test]
    fn anything_else_prints_the_usage() {
        for args in [
            &["help"][..],
            &["--help"],
            &["Serve"],
            &["serve", "now"],
            &["healthcheck", "--verbose"],
            &[""],
        ] {
            let text = parse(args).unwrap_err();
            assert!(text.contains(USAGE), "{args:?}: {text}");
        }
    }
}
