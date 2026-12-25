//! Thin sqlx-style async query layer on top of Turso DB.
//!
//! It offers the subset of the sqlx API that ffplayout uses (`query`,
//! `query_as`, `query_scalar`, pools, transactions, `FromRow`, migrations),
//! so the database engine can be swapped without touching every query.

use std::{fmt, marker::PhantomData, sync::Arc};

pub use turso::Value;
pub use turso_sql_macros::{FromRow, migrate};

pub mod migrate_types;
mod pool;
mod query;
mod value;

pub use pool::{
    Connection, Pool, PoolConnection, PoolOptions, SqliteConnectOptions, SqliteJournalMode,
    SqlitePoolOptions, SqliteSynchronous, Transaction,
};
pub use query::{
    AssertSqlSafe, ExecConn, Executor, IntoSql, Query, QueryAs, QueryBuilder, QueryResult, QueryScalar,
    raw_sql, query, query_as, query_scalar,
};
pub use value::{ColumnIndex, Decode, Encode, FromRow, Json, Row, SqliteRow};

/// `sqlx::migrate` equivalent.
pub mod migrate {
    pub use crate::migrate_types::{
        MigrateDatabase, MigrateError, Migration, MigrationType, Migrator,
    };
}

/// `sqlx::sqlite` equivalent.
pub mod sqlite {
    pub use crate::{
        Connection as SqliteConnection, PoolOptions as SqlitePoolOptionsGeneric,
        SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
        query::QueryResult as SqliteQueryResult, value::SqliteRow,
    };
    pub type SqlitePool = crate::Pool<crate::Sqlite>;
}

/// `sqlx::types` equivalent.
pub mod types {
    pub use crate::value::Json;
}

pub type SqlitePool = Pool<Sqlite>;
pub type SqliteConnection = Connection;
pub type SqliteQueryResult = QueryResult;
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Marker type for the (SQLite-compatible) database dialect.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sqlite;

#[derive(Debug)]
pub enum Error {
    RowNotFound,
    ColumnNotFound(String),
    Decode(String),
    Database(String),
    PoolTimedOut,
    PoolClosed,
    Configuration(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RowNotFound => write!(f, "no rows returned by a query that expected to return at least one row"),
            Self::ColumnNotFound(name) => write!(f, "no column found for name: {name}"),
            Self::Decode(msg) => write!(f, "error occurred while decoding: {msg}"),
            Self::Database(msg) => write!(f, "error returned from database: {msg}"),
            Self::PoolTimedOut => write!(f, "pool timed out while waiting for an open connection"),
            Self::PoolClosed => write!(f, "attempted to acquire a connection on a closed pool"),
            Self::Configuration(msg) => write!(f, "error with configuration: {msg}"),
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

#[doc(hidden)]
pub(crate) struct Phantom<T>(PhantomData<fn() -> T>);

impl<T> Default for Phantom<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<T> Clone for Phantom<T> {
    fn clone(&self) -> Self {
        Self(PhantomData)
    }
}

pub(crate) type Columns = Arc<Vec<String>>;
