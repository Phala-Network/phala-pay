//! Statements with at most one parameter, for the rows a test arranges or inspects itself. A
//! failing one names the test's line. Statements with more parameters use `sqlx`.

use std::panic::Location;

use anyhow::{Context as _, Result};
use sqlx::postgres::PgRow;
use sqlx::{Decode, Encode, FromRow, PgPool, Postgres, Type};

/// Runs `statement`.
#[track_caller]
pub fn execute(pool: &PgPool, statement: &'static str) -> impl Future<Output = Result<()>> {
    let at = Location::caller();
    async move {
        let done = sqlx::query(statement).execute(pool).await;
        done.with_context(|| format!("statement at {at}"))?;
        Ok(())
    }
}

/// Runs `statement` with `parameter` as `$1`.
#[track_caller]
pub fn execute_for<'q, P>(
    pool: &'q PgPool,
    statement: &'static str,
    parameter: P,
) -> impl Future<Output = Result<()>> + use<'q, P>
where
    P: Encode<'q, Postgres> + Type<Postgres> + Send + 'q,
{
    let at = Location::caller();
    async move {
        let done = sqlx::query(statement).bind(parameter).execute(pool).await;
        done.with_context(|| format!("statement at {at}"))?;
        Ok(())
    }
}

/// The one row `query` selects.
#[track_caller]
pub fn row<'q, T>(pool: &'q PgPool, query: &'static str) -> impl Future<Output = Result<T>>
where
    T: for<'r> FromRow<'r, PgRow> + Send + Unpin + 'q,
{
    let at = Location::caller();
    async move {
        let row = sqlx::query_as(query).fetch_one(pool).await;
        row.with_context(|| format!("query at {at}"))
    }
}

/// The one row `query` selects with `parameter` as `$1`.
#[track_caller]
pub fn row_for<'q, T, P>(
    pool: &'q PgPool,
    query: &'static str,
    parameter: P,
) -> impl Future<Output = Result<T>> + use<'q, T, P>
where
    T: for<'r> FromRow<'r, PgRow> + Send + Unpin + 'q,
    P: Encode<'q, Postgres> + Type<Postgres> + Send + 'q,
{
    let at = Location::caller();
    async move {
        let row = sqlx::query_as(query).bind(parameter).fetch_one(pool).await;
        row.with_context(|| format!("query at {at}"))
    }
}

/// The one value `query` selects.
#[track_caller]
pub fn value<'q, T>(pool: &'q PgPool, query: &'static str) -> impl Future<Output = Result<T>>
where
    T: for<'r> Decode<'r, Postgres> + Type<Postgres> + Send + Unpin + 'q,
{
    let row = row::<(T,)>(pool, query);
    async move { Ok(row.await?.0) }
}

/// The one value `query` selects with `parameter` as `$1`.
#[track_caller]
pub fn value_for<'q, T, P>(
    pool: &'q PgPool,
    query: &'static str,
    parameter: P,
) -> impl Future<Output = Result<T>> + use<'q, T, P>
where
    T: for<'r> Decode<'r, Postgres> + Type<Postgres> + Send + Unpin + 'q,
    P: Encode<'q, Postgres> + Type<Postgres> + Send + 'q,
{
    let row = row_for::<(T,), P>(pool, query, parameter);
    async move { Ok(row.await?.0) }
}

/// The number `query` counts.
#[track_caller]
pub fn count<'q>(
    pool: &'q PgPool,
    query: &'static str,
) -> impl Future<Output = Result<i64>> + use<'q> {
    value(pool, query)
}
