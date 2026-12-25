use std::{future::Future, marker::PhantomData, ops::Deref, pin::Pin};

use crate::{Error, Phantom, Result, Sqlite, Value, pool::{Connection, Pool, PoolConnection}, value::{Decode, Encode, FromRow, SqliteRow}};

/// Result of a statement that does not return rows.
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryResult {
    pub(crate) rows_affected: u64,
    pub(crate) last_insert_rowid: i64,
}

impl QueryResult {
    pub fn rows_affected(&self) -> u64 {
        self.rows_affected
    }

    pub fn last_insert_rowid(&self) -> i64 {
        self.last_insert_rowid
    }
}

/// Marks a dynamically built statement as safe to execute.
pub struct AssertSqlSafe<T>(pub T);

pub trait IntoSql {
    fn into_sql(self) -> String;
}

impl IntoSql for &str {
    fn into_sql(self) -> String {
        self.to_string()
    }
}

impl IntoSql for String {
    fn into_sql(self) -> String {
        self
    }
}

impl IntoSql for &String {
    fn into_sql(self) -> String {
        self.clone()
    }
}

impl<T: Into<String>> IntoSql for AssertSqlSafe<T> {
    fn into_sql(self) -> String {
        self.0.into()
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
    type Database;

    fn acquire(self) -> AcquireFuture<'e>;
}

impl<'e> Executor<'e> for &'e mut Connection {
    type Database = Sqlite;

    fn acquire(self) -> AcquireFuture<'e> {
        Box::pin(async move { Ok(ExecConn::Borrowed(&*self)) })
    }
}

impl<'e> Executor<'e> for &'e mut PoolConnection {
    type Database = Sqlite;

    fn acquire(self) -> AcquireFuture<'e> {
        Box::pin(async move { Ok(ExecConn::Borrowed(&**self)) })
    }
}

impl<'e> Executor<'e> for &'e Pool<Sqlite> {
    type Database = Sqlite;

    fn acquire(self) -> AcquireFuture<'e> {
        Box::pin(async move { Ok(ExecConn::Owned(Pool::acquire(self).await?)) })
    }
}

pub struct Query<DB = Sqlite> {
    sql: String,
    params: Vec<Value>,
    _db: Phantom<DB>,
}

pub fn query<DB>(sql: impl IntoSql) -> Query<DB> {
    Query {
        sql: numbered_params(&sql.into_sql()),
        params: Vec::new(),
        _db: Phantom::default(),
    }
}

impl<DB> Query<DB> {
    #[must_use]
    pub fn bind<T: Encode>(mut self, value: T) -> Self {
        self.params.push(value.encode());
        self
    }

    pub async fn execute<'e, E>(self, executor: E) -> Result<QueryResult>
    where
        E: Executor<'e, Database = DB>,
    {
        executor.acquire().await?.exec(&self.sql, self.params).await
    }

    pub async fn fetch_all<'e, E>(self, executor: E) -> Result<Vec<SqliteRow>>
    where
        E: Executor<'e, Database = DB>,
    {
        executor.acquire().await?.fetch(&self.sql, self.params).await
    }

    pub async fn fetch_optional<'e, E>(self, executor: E) -> Result<Option<SqliteRow>>
    where
        E: Executor<'e, Database = DB>,
    {
        Ok(self.fetch_all(executor).await?.into_iter().next())
    }

    pub async fn fetch_one<'e, E>(self, executor: E) -> Result<SqliteRow>
    where
        E: Executor<'e, Database = DB>,
    {
        self.fetch_optional(executor).await?.ok_or(Error::RowNotFound)
    }
}

pub struct QueryAs<DB, O> {
    inner: Query<DB>,
    _out: PhantomData<fn() -> O>,
}

pub fn query_as<DB, O>(sql: impl IntoSql) -> QueryAs<DB, O>
where
    O: for<'r> FromRow<'r, SqliteRow>,
{
    QueryAs {
        inner: query(sql),
        _out: PhantomData,
    }
}

impl<DB, O> QueryAs<DB, O>
where
    O: for<'r> FromRow<'r, SqliteRow>,
{
    #[must_use]
    pub fn bind<T: Encode>(mut self, value: T) -> Self {
        self.inner = self.inner.bind(value);
        self
    }

    pub async fn fetch_all<'e, E>(self, executor: E) -> Result<Vec<O>>
    where
        E: Executor<'e, Database = DB>,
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
        E: Executor<'e, Database = DB>,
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
        E: Executor<'e, Database = DB>,
    {
        self.fetch_optional(executor).await?.ok_or(Error::RowNotFound)
    }
}

pub struct QueryScalar<DB, O> {
    inner: Query<DB>,
    _out: PhantomData<fn() -> O>,
}

pub fn query_scalar<DB, O: Decode>(sql: impl IntoSql) -> QueryScalar<DB, O> {
    QueryScalar {
        inner: query(sql),
        _out: PhantomData,
    }
}

impl<DB, O: Decode> QueryScalar<DB, O> {
    #[must_use]
    pub fn bind<T: Encode>(mut self, value: T) -> Self {
        self.inner = self.inner.bind(value);
        self
    }

    pub async fn fetch_all<'e, E>(self, executor: E) -> Result<Vec<O>>
    where
        E: Executor<'e, Database = DB>,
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
        E: Executor<'e, Database = DB>,
    {
        Ok(self.fetch_all(executor).await?.into_iter().next())
    }

    pub async fn fetch_one<'e, E>(self, executor: E) -> Result<O>
    where
        E: Executor<'e, Database = DB>,
    {
        self.fetch_optional(executor).await?.ok_or(Error::RowNotFound)
    }
}

/// One or more statements without parameters.
pub struct RawSql(String);

pub fn raw_sql(sql: impl IntoSql) -> RawSql {
    RawSql(sql.into_sql())
}

impl RawSql {
    pub async fn execute<'e, E>(self, executor: E) -> Result<QueryResult>
    where
        E: Executor<'e, Database = Sqlite>,
    {
        executor.acquire().await?.exec_batch(&self.0).await
    }
}

pub struct QueryBuilder<DB = Sqlite> {
    query: Query<DB>,
}

impl<DB> QueryBuilder<DB> {
    pub fn new(sql: impl IntoSql) -> Self {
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

    pub fn build(&mut self) -> Query<DB> {
        Query {
            sql: self.query.sql.clone(),
            params: self.query.params.clone(),
            _db: Phantom::default(),
        }
    }
}

/// Rewrite `$N` placeholders to `?N`, so each binds by its explicit index
/// (sqlx semantics) instead of by order of first appearance.
fn numbered_params(sql: &str) -> String {
    if !sql.contains('$') {
        return sql.to_string();
    }

    let mut out = String::with_capacity(sql.len());
    let mut quote: Option<char> = None;
    let mut chars = sql.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                out.push(c);
            }
            None => match c {
                '\'' | '"' | '`' => {
                    quote = Some(c);
                    out.push(c);
                }
                '$' if chars.peek().is_some_and(char::is_ascii_digit) => out.push('?'),
                _ => out.push(c),
            },
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::numbered_params;

    #[test]
    fn rewrites_placeholders_outside_literals() {
        assert_eq!(
            numbered_params("SELECT '$1', $2, x ->> $1 FROM t WHERE a = \"$3\""),
            "SELECT '$1', ?2, x ->> ?1 FROM t WHERE a = \"$3\""
        );
    }
}
