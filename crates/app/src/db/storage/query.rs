use std::{future::Future, marker::PhantomData, ops::Deref, pin::Pin};

use super::{
    Connection, DbRow, Decode, Error, FromRow, Pool, Result, Value, pool::PoolConnection,
    value::Encode,
};

/// Result of a statement that does not return rows.
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryResult {
    pub(crate) rows_affected: u64,
}

impl QueryResult {
    pub fn rows_affected(&self) -> u64 {
        self.rows_affected
    }
}

/// A connection prepared by an [`Executor`].
pub enum ExecConn<'e> {
    Borrowed(&'e Connection),
    Owned(PoolConnection),
}

impl Deref for ExecConn<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            Self::Borrowed(conn) => conn,
            Self::Owned(conn) => conn,
        }
    }
}

pub type AcquireFuture<'e> = Pin<Box<dyn Future<Output = Result<ExecConn<'e>>> + Send + 'e>>;

/// Something statements can run on: a pool, or a single connection.
pub trait Executor<'e>: Sized + Send {
    fn acquire(self) -> AcquireFuture<'e>;
}

impl<'e> Executor<'e> for &'e mut Connection {
    fn acquire(self) -> AcquireFuture<'e> {
        Box::pin(async move { Ok(ExecConn::Borrowed(&*self)) })
    }
}

impl<'e> Executor<'e> for &'e mut PoolConnection {
    fn acquire(self) -> AcquireFuture<'e> {
        Box::pin(async move { Ok(ExecConn::Borrowed(self)) })
    }
}

impl<'e> Executor<'e> for &'e Pool {
    fn acquire(self) -> AcquireFuture<'e> {
        Box::pin(async move { Ok(ExecConn::Owned(Pool::acquire(self).await?)) })
    }
}

pub struct Query {
    sql: String,
    params: Vec<Value>,
}

pub fn query(sql: impl Into<String>) -> Query {
    Query {
        sql: sql.into(),
        params: Vec::new(),
    }
}

impl Query {
    #[must_use]
    pub fn bind<T: Encode>(mut self, value: T) -> Self {
        self.params.push(value.encode());
        self
    }

    pub async fn execute<'e, E>(self, executor: E) -> Result<QueryResult>
    where
        E: Executor<'e>,
    {
        executor.acquire().await?.exec(&self.sql, self.params).await
    }

    pub async fn fetch_all<'e, E>(self, executor: E) -> Result<Vec<DbRow>>
    where
        E: Executor<'e>,
    {
        executor
            .acquire()
            .await?
            .fetch(&self.sql, self.params)
            .await
    }

    pub async fn fetch_optional<'e, E>(self, executor: E) -> Result<Option<DbRow>>
    where
        E: Executor<'e>,
    {
        Ok(self.fetch_all(executor).await?.into_iter().next())
    }

    pub async fn fetch_one<'e, E>(self, executor: E) -> Result<DbRow>
    where
        E: Executor<'e>,
    {
        self.fetch_optional(executor)
            .await?
            .ok_or(Error::RowNotFound)
    }
}

pub struct QueryAs<O> {
    inner: Query,
    _out: PhantomData<fn() -> O>,
}

pub fn query_as<O>(sql: impl Into<String>) -> QueryAs<O>
where
    O: FromRow,
{
    QueryAs {
        inner: query(sql),
        _out: PhantomData,
    }
}

impl<O> QueryAs<O>
where
    O: FromRow,
{
    #[must_use]
    pub fn bind<T: Encode>(mut self, value: T) -> Self {
        self.inner = self.inner.bind(value);
        self
    }

    pub async fn fetch_all<'e, E>(self, executor: E) -> Result<Vec<O>>
    where
        E: Executor<'e>,
    {
        self.inner
            .fetch_all(executor)
            .await?
            .iter()
            .map(O::from_row)
            .collect()
    }

    pub async fn fetch_optional<'e, E>(self, executor: E) -> Result<Option<O>>
    where
        E: Executor<'e>,
    {
        self.inner
            .fetch_optional(executor)
            .await?
            .as_ref()
            .map(O::from_row)
            .transpose()
    }

    pub async fn fetch_one<'e, E>(self, executor: E) -> Result<O>
    where
        E: Executor<'e>,
    {
        self.fetch_optional(executor)
            .await?
            .ok_or(Error::RowNotFound)
    }
}

pub struct QueryScalar<O> {
    inner: Query,
    _out: PhantomData<fn() -> O>,
}

pub fn query_scalar<O: Decode>(sql: impl Into<String>) -> QueryScalar<O> {
    QueryScalar {
        inner: query(sql),
        _out: PhantomData,
    }
}

impl<O: Decode> QueryScalar<O> {
    #[must_use]
    pub fn bind<T: Encode>(mut self, value: T) -> Self {
        self.inner = self.inner.bind(value);
        self
    }

    pub async fn fetch_all<'e, E>(self, executor: E) -> Result<Vec<O>>
    where
        E: Executor<'e>,
    {
        self.inner
            .fetch_all(executor)
            .await?
            .into_iter()
            .map(|row| {
                row.values
                    .into_iter()
                    .next()
                    .ok_or_else(|| Error::Decode("no column returned".into()))
                    .and_then(O::decode)
            })
            .collect()
    }

    pub async fn fetch_optional<'e, E>(self, executor: E) -> Result<Option<O>>
    where
        E: Executor<'e>,
    {
        Ok(self.fetch_all(executor).await?.into_iter().next())
    }

    pub async fn fetch_one<'e, E>(self, executor: E) -> Result<O>
    where
        E: Executor<'e>,
    {
        self.fetch_optional(executor)
            .await?
            .ok_or(Error::RowNotFound)
    }
}

/// One or more statements without parameters.
pub struct RawSql(String);

pub fn raw_sql(sql: impl Into<String>) -> RawSql {
    RawSql(sql.into())
}

impl RawSql {
    pub async fn execute<'e, E>(self, executor: E) -> Result<QueryResult>
    where
        E: Executor<'e>,
    {
        executor.acquire().await?.exec_batch(&self.0).await
    }
}

pub struct QueryBuilder {
    query: Query,
}

impl QueryBuilder {
    pub fn new(sql: impl Into<String>) -> Self {
        Self { query: query(sql) }
    }

    pub fn push(&mut self, sql: impl AsRef<str>) -> &mut Self {
        self.query.sql.push_str(sql.as_ref());
        self
    }

    pub fn push_bind<T: Encode>(&mut self, value: T) -> &mut Self {
        self.query.params.push(value.encode());
        self.query.sql.push('?');
        self
    }

    pub fn build(self) -> Query {
        self.query
    }
}
