//! One-line statements for the rows a test arranges or inspects itself. A failing statement names
//! the test's line. Statements with several parameters use `sqlx` directly.

use std::panic::Location;

use anyhow::{Context as _, Result};
use sqlx::postgres::Postgres;
use sqlx::{Decode, Encode, PgPool, Type};

/// Runs `statement`; returns the number of rows it changed.
#[track_caller]
pub fn execute(pool: &PgPool, statement: &'static str) -> impl Future<Output = Result<u64>> {
    let at = Location::caller();
    async move {
        let done = sqlx::query(statement).execute(pool).await;
        Ok(done
            .with_context(|| format!("statement at {at}"))?
            .rows_affected())
    }
}

/// Runs `statement`, whose `$1` is `parameter`; returns the number of rows it changed.
#[track_caller]
pub fn execute_with<'q, P>(
    pool: &'q PgPool,
    statement: &'static str,
    parameter: P,
) -> impl Future<Output = Result<u64>>
where
    P: Encode<'q, Postgres> + Type<Postgres> + 'q,
{
    let at = Location::caller();
    async move {
        let done = sqlx::query(statement).bind(parameter).execute(pool).await;
        Ok(done
            .with_context(|| format!("statement at {at}"))?
            .rows_affected())
    }
}

/// The one value `query` selects.
#[track_caller]
pub fn value<'q, T>(pool: &'q PgPool, query: &'static str) -> impl Future<Output = Result<T>>
where
    T: for<'r> Decode<'r, Postgres> + Type<Postgres> + Send + Unpin + 'q,
{
    let at = Location::caller();
    async move {
        let value = sqlx::query_scalar(query).fetch_one(pool).await;
        value.with_context(|| format!("query at {at}"))
    }
}

/// The one value `query`, whose `$1` is `parameter`, selects.
#[track_caller]
pub fn value_with<'q, T, P>(
    pool: &'q PgPool,
    query: &'static str,
    parameter: P,
) -> impl Future<Output = Result<T>>
where
    T: for<'r> Decode<'r, Postgres> + Type<Postgres> + Send + Unpin + 'q,
    P: Encode<'q, Postgres> + Type<Postgres> + 'q,
{
    let at = Location::caller();
    async move {
        let value = sqlx::query_scalar(query).bind(parameter).fetch_one(pool);
        value.await.with_context(|| format!("query at {at}"))
    }
}
