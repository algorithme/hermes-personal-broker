use std::process::ExitCode;

use hermes_personal_broker::{LOG_FILTER, app, config::Config};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> ExitCode {
    // Fixed filter; RUST_LOG is deliberately ignored. No `log` bridge is installed, so
    // async-imap's own `log` output (which includes the LOGIN line) never appears.
    let filter: Targets = LOG_FILTER.parse().expect("LOG_FILTER is valid");
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(filter)
        .init();
    // The default panic hook prints the panic message, which can quote the text being
    // processed (mail). Log only where it happened.
    std::panic::set_hook(Box::new(|info| {
        tracing::error!(location = ?info.location(), "panic (message withheld: it may contain mail content)");
    }));

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(message) => {
            tracing::error!("configuration error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let listener = match tokio::net::TcpListener::bind(config.listen_addr).await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!("cannot listen on {}: {e}", config.listen_addr);
            return ExitCode::FAILURE;
        }
    };
    // Account names only: they are the operator's labels, while addresses and hosts stay out.
    let accounts: Vec<&str> = config.accounts.iter().map(|a| a.name.as_str()).collect();
    tracing::info!(addr = %config.listen_addr, accounts = %accounts.join(","), "broker listening");
    if let Err(e) = axum::serve(listener, app(&config))
        .with_graceful_shutdown(shutdown())
        .await
    {
        tracing::error!("server error: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Resolves on SIGTERM (docker stop) or Ctrl-C; as PID 1 the process would otherwise ignore SIGTERM.
async fn shutdown() {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("can install a SIGTERM handler");
    tokio::select! {
        _ = ctrl_c => {},
        _ = term.recv() => {},
    }
}
