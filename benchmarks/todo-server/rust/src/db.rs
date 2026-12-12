//! SQLite access: a reader pool and a single-connection writer pool, with all SQLite calls run on
//! tokio's blocking pool so they never stall the async workers.
//!
//! SQLite allows one writer at a time. Funnelling writes through one connection makes them queue
//! asynchronously in the pool instead of spinning in `busy_timeout`; WAL lets readers run alongside.

use std::path::PathBuf;

use deadpool::Runtime;
use deadpool::managed::{self, Metrics, Pool, RecycleResult};
use rusqlite::Connection;

use crate::error::ApiError;

const SCHEMA: &str = include_str!("../../schema.sql");

/// Per-connection settings: `schema.sql` sets them too, but only on the connection that runs it.
const CONNECTION_PRAGMAS: &str = "
    PRAGMA foreign_keys = ON;
    PRAGMA busy_timeout = 5000;
    PRAGMA synchronous = NORMAL;
";

/// Enough for every statement the app prepares, so `prepare_cached` never evicts.
const STATEMENT_CACHE: usize = 32;

#[derive(Clone)]
pub struct Db {
    readers: Pool<SqliteManager>,
    writer: Pool<SqliteManager>,
}

impl Db {
    /// Runs `schema.sql` once, then builds the pools and opens one connection of each kind.
    pub async fn open(path: PathBuf, readers: usize) -> Result<Self, Box<dyn std::error::Error>> {
        let schema_path = path.clone();
        tokio::task::spawn_blocking(move || Connection::open(schema_path)?.execute_batch(SCHEMA))
            .await??;

        let db = Self {
            readers: build_pool(path.clone(), true, readers)?,
            writer: build_pool(path, false, 1)?,
        };
        // Fail fast if the file cannot be opened, rather than on the first request.
        drop(db.readers.get().await.map_err(|e| e.to_string())?);
        drop(db.writer.get().await.map_err(|e| e.to_string())?);
        Ok(db)
    }

    pub async fn read<T, F>(&self, f: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
    {
        run(&self.readers, f).await
    }

    pub async fn write<T, F>(&self, f: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
    {
        run(&self.writer, f).await
    }
}

async fn run<T, F>(pool: &Pool<SqliteManager>, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
{
    let conn = pool.get().await.map_err(ApiError::internal)?;
    // The connection moves into the blocking task and returns to the pool when it drops there.
    tokio::task::spawn_blocking(move || f(&conn))
        .await
        .map_err(ApiError::internal)?
}

fn build_pool(
    path: PathBuf,
    read_only: bool,
    size: usize,
) -> Result<Pool<SqliteManager>, managed::BuildError> {
    Pool::builder(SqliteManager { path, read_only })
        .max_size(size)
        .runtime(Runtime::Tokio1)
        .build()
}

struct SqliteManager {
    path: PathBuf,
    read_only: bool,
}

impl managed::Manager for SqliteManager {
    type Type = Connection;
    type Error = rusqlite::Error;

    async fn create(&self) -> Result<Connection, rusqlite::Error> {
        let (path, read_only) = (self.path.clone(), self.read_only);
        let opened = tokio::task::spawn_blocking(move || {
            let conn = Connection::open(path)?;
            conn.execute_batch(CONNECTION_PRAGMAS)?;
            if read_only {
                conn.execute_batch("PRAGMA query_only = ON;")?;
            }
            conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
            Ok(conn)
        })
        .await;
        opened.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    }

    /// No round trip: a connection only breaks if its file does, and then every query reports it.
    async fn recycle(&self, _: &mut Connection, _: &Metrics) -> RecycleResult<rusqlite::Error> {
        Ok(())
    }
}
