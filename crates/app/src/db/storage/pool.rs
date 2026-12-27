use std::{
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{Columns, DbRow, Error, QueryResult, Result, Value};

#[derive(Clone, Debug)]
pub struct OpenOptions {
    filename: PathBuf,
    create_if_missing: bool,
    busy_timeout: Duration,
    read_only: bool,
}

impl OpenOptions {
    pub fn new() -> Self {
        Self {
            filename: PathBuf::from(":memory:"),
            create_if_missing: false,
            busy_timeout: Duration::from_secs(5),
            read_only: false,
        }
    }

    #[must_use]
    pub fn filename(mut self, filename: impl AsRef<Path>) -> Self {
        self.filename = filename.as_ref().to_path_buf();
        self
    }

    #[must_use]
    pub fn create_if_missing(mut self, create: bool) -> Self {
        self.create_if_missing = create;
        self
    }

    #[must_use]
    pub fn busy_timeout(mut self, timeout: Duration) -> Self {
        self.busy_timeout = timeout;
        self
    }

    #[must_use]
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl FromStr for OpenOptions {
    type Err = Error;

    fn from_str(path: &str) -> Result<Self> {
        Ok(Self::new().filename(path))
    }
}

pub(crate) fn is_memory(path: &Path) -> bool {
    path.as_os_str() == ":memory:"
}

/// A single database connection.
///
/// Statements are serialized per connection. A transaction dropped without
/// commit/rollback is rolled back before the next statement runs.
pub struct Connection {
    inner: turso::Connection,
    gate: Arc<tokio::sync::Mutex<()>>,
    dangling: Arc<AtomicBool>,
}

impl Connection {
    fn new(inner: turso::Connection) -> Self {
        Self {
            inner,
            gate: Arc::default(),
            dangling: Arc::default(),
        }
    }

    async fn recover(&self) -> Result<()> {
        if self.dangling.swap(false, Ordering::SeqCst) {
            self.inner.execute("ROLLBACK", ()).await?;
        }

        Ok(())
    }

    pub(crate) async fn exec(&self, sql: &str, params: Vec<Value>) -> Result<QueryResult> {
        let _guard = self.gate.lock().await;
        self.recover().await?;
        let rows_affected = self.inner.execute(sql, params).await?;

        Ok(QueryResult { rows_affected })
    }

    pub(crate) async fn exec_batch(&self, sql: &str) -> Result<QueryResult> {
        let _guard = self.gate.lock().await;
        self.recover().await?;
        self.inner.execute_batch(sql).await?;

        Ok(QueryResult { rows_affected: 0 })
    }

    pub(crate) async fn fetch(&self, sql: &str, params: Vec<Value>) -> Result<Vec<DbRow>> {
        let _guard = self.gate.lock().await;
        self.recover().await?;
        let mut rows = self.inner.query(sql, params).await?;
        let columns: Columns = Arc::new(rows.column_names());
        let mut result = Vec::new();

        while let Some(row) = rows.next().await? {
            let values = (0..row.column_count())
                .map(|idx| row.get_value(idx))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            result.push(DbRow {
                columns: columns.clone(),
                values,
            });
        }

        Ok(result)
    }

    /// Start a transaction that borrows this connection.
    pub async fn begin(&mut self) -> Result<Transaction<'_>> {
        self.exec("BEGIN", Vec::new()).await?;

        Ok(Transaction {
            conn: TxConn::Borrowed(self),
            done: false,
        })
    }

    fn rollback_later(&self) {
        self.dangling.store(true, Ordering::SeqCst);

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let conn = Connection {
                inner: self.inner.clone(),
                gate: self.gate.clone(),
                dangling: self.dangling.clone(),
            };
            handle.spawn(async move {
                let _guard = conn.gate.lock().await;
                let _ = conn.recover().await;
            });
        }
    }
}

struct PoolInner {
    db: turso::Database,
    idle: Mutex<Vec<Connection>>,
    semaphore: Arc<Semaphore>,
    closed: AtomicBool,
    busy_timeout: Duration,
    acquire_timeout: Duration,
    max_connections: u32,
}

/// Connection pool.
pub struct Pool {
    inner: Arc<PoolInner>,
}

impl Clone for Pool {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool").finish_non_exhaustive()
    }
}

impl Pool {
    pub async fn connect(url: &str) -> Result<Self> {
        PoolOptions::new().connect(url).await
    }
}

impl Pool {
    pub async fn acquire(&self) -> Result<PoolConnection> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(Error::PoolClosed);
        }

        let permit = tokio::time::timeout(
            self.inner.acquire_timeout,
            self.inner.semaphore.clone().acquire_owned(),
        )
        .await
        .map_err(|_| Error::PoolTimedOut)?
        .map_err(|_| Error::PoolClosed)?;

        let idle = self.inner.idle.lock().unwrap().pop();
        let conn = match idle {
            Some(conn) => conn,
            None => {
                let conn = Connection::new(self.inner.db.connect()?);
                conn.inner.busy_timeout(self.inner.busy_timeout)?;
                conn.inner.execute("PRAGMA foreign_keys = ON", ()).await?;
                conn
            }
        };

        Ok(PoolConnection {
            conn: Some(conn),
            pool: self.inner.clone(),
            _permit: permit,
        })
    }

    pub async fn begin(&self) -> Result<Transaction<'static>> {
        self.begin_with("BEGIN").await
    }

    pub async fn begin_with(&self, statement: &str) -> Result<Transaction<'static>> {
        let conn = self.acquire().await?;
        conn.exec(statement, Vec::new()).await?;

        Ok(Transaction {
            conn: TxConn::Owned(conn),
            done: false,
        })
    }

    pub async fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.semaphore.close();
        // Wait for outstanding connections so the file is released.
        let deadline = tokio::time::Instant::now() + self.inner.acquire_timeout;
        loop {
            self.inner.idle.lock().unwrap().clear();
            if self.inner.semaphore.available_permits() >= self.inner.max_connections as usize
                || tokio::time::Instant::now() >= deadline
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }
}

/// A connection checked out of a [`Pool`]; returned on drop.
pub struct PoolConnection {
    conn: Option<Connection>,
    pool: Arc<PoolInner>,
    _permit: OwnedSemaphorePermit,
}

impl Deref for PoolConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("connection already released")
    }
}

impl DerefMut for PoolConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("connection already released")
    }
}

impl Drop for PoolConnection {
    fn drop(&mut self) {
        let mut idle = self.pool.idle.lock().unwrap();
        if let Some(conn) = self.conn.take()
            && !self.pool.closed.load(Ordering::SeqCst)
        {
            idle.push(conn);
        }
    }
}

enum TxConn<'c> {
    Owned(PoolConnection),
    Borrowed(&'c mut Connection),
}

/// An open transaction; rolled back on drop unless committed.
pub struct Transaction<'c> {
    conn: TxConn<'c>,
    done: bool,
}

impl Transaction<'_> {
    pub async fn commit(mut self) -> Result<()> {
        self.exec("COMMIT", Vec::new()).await?;
        self.done = true;

        Ok(())
    }

    pub async fn rollback(mut self) -> Result<()> {
        self.exec("ROLLBACK", Vec::new()).await?;
        self.done = true;

        Ok(())
    }
}

impl Deref for Transaction<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match &self.conn {
            TxConn::Owned(conn) => conn,
            TxConn::Borrowed(conn) => conn,
        }
    }
}

impl DerefMut for Transaction<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        match &mut self.conn {
            TxConn::Owned(conn) => conn,
            TxConn::Borrowed(conn) => conn,
        }
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.deref().rollback_later();
        }
    }
}

pub struct PoolOptions {
    max_connections: u32,
    acquire_timeout: Duration,
}

impl Default for PoolOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl PoolOptions {
    pub fn new() -> Self {
        Self {
            max_connections: 10,
            acquire_timeout: Duration::from_secs(30),
        }
    }

    #[must_use]
    pub fn max_connections(mut self, max: u32) -> Self {
        self.max_connections = max.max(1);
        self
    }

    #[must_use]
    pub fn acquire_timeout(mut self, timeout: Duration) -> Self {
        self.acquire_timeout = timeout;
        self
    }

    pub async fn connect(self, url: &str) -> Result<Pool> {
        self.connect_with(url.parse()?).await
    }

    pub async fn connect_with(self, options: OpenOptions) -> Result<Pool> {
        let memory = is_memory(&options.filename);

        if !memory && !options.create_if_missing && !options.filename.exists() {
            return Err(Error::Database(format!(
                "unable to open database file: {}",
                options.filename.display()
            )));
        }

        let path = options.filename.to_string_lossy();
        let db = turso::Builder::new_local(&path)
            .read_only(options.read_only)
            // The CLI must reach a database that a running service has open.
            .experimental_multiprocess_wal(!memory)
            .build()
            .await?;

        Ok(Pool {
            inner: Arc::new(PoolInner {
                db,
                idle: Mutex::default(),
                semaphore: Arc::new(Semaphore::new(self.max_connections as usize)),
                closed: AtomicBool::new(false),
                busy_timeout: options.busy_timeout,
                acquire_timeout: self.acquire_timeout,
                max_connections: self.max_connections,
            }),
        })
    }
}
