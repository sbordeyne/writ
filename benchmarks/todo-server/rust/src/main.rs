//! todo-server: the Rust implementation of ../SPEC.md (axum + tokio + rusqlite).
//!
//! Env: `PORT` (default 8080), `DB_PATH` (default /data/todo.db). The tokio runtime sizes itself to
//! the CPUs the process may use (cgroup quota included); `TOKIO_WORKER_THREADS` overrides it.

mod api;
mod db;
mod error;
mod extract;

use std::path::PathBuf;
use std::thread::available_parallelism;

use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = std::env::var("PORT").map_or(Ok(8080), |p| p.parse())?;
    let db_path =
        PathBuf::from(std::env::var("DB_PATH").unwrap_or_else(|_| "/data/todo.db".into()));

    let cpus = available_parallelism().map_or(1, std::num::NonZero::get);
    // Reads are short and CPU-bound once pages are cached; a few per CPU covers the odd disk wait.
    let readers = (cpus * 2).max(4);
    let db = db::Db::open(db_path.clone(), readers).await?;

    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    let workers = tokio::runtime::Handle::current().metrics().num_workers();
    eprintln!(
        "todo-server on :{port}, db {}, {workers} worker(s), {readers} reader(s) + 1 writer",
        db_path.display()
    );

    axum::serve(listener, api::router(db))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Resolves on SIGINT or SIGTERM (`docker stop`), so in-flight requests finish.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = term => {} }
}
