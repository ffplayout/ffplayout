//! Local Turso connections, transactions and typed application queries.

use std::{fmt, sync::Arc};

mod pool;
mod query;
mod value;

pub(crate) use pool::Transaction;
pub use pool::{Connection, OpenOptions, Pool, PoolOptions};
pub use query::{Executor, QueryBuilder, QueryResult, query, query_as, query_scalar, raw_sql};
pub use turso::Value;
pub use value::{DbRow, Decode, FromRow, Json, Row};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Error {
    RowNotFound,
    ColumnNotFound(String),
    Decode(String),
    Database(String),
    PoolTimedOut,
    PoolClosed,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RowNotFound => write!(
                f,
                "no rows returned by a query that expected to return at least one row"
            ),
            Self::ColumnNotFound(name) => write!(f, "no column found for name: {name}"),
            Self::Decode(msg) => write!(f, "error occurred while decoding: {msg}"),
            Self::Database(msg) => write!(f, "error returned from database: {msg}"),
            Self::PoolTimedOut => write!(f, "pool timed out while waiting for an open connection"),
            Self::PoolClosed => write!(f, "attempted to acquire a connection on a closed pool"),
        }
    }
}

impl std::error::Error for Error {}

impl From<turso::Error> for Error {
    fn from(err: turso::Error) -> Self {
        Self::Database(err.to_string())
    }
}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Self::Database(err.to_string())
    }
}

type Columns = Arc<Vec<String>>;
