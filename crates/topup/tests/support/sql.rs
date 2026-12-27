//! Statements without parameters, for the rows a test arranges or inspects itself. A failing one
//! names the test's line. Statements with parameters use `sqlx`.

use std::panic::Location;

use anyhow::{Context as _, Result};
use sqlx::{Decode, PgPool, Postgres, Type};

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

/// The number `query` counts.
#[track_caller]
pub fn count<'q>(
    pool: &'q PgPool,
    query: &'static str,
) -> impl Future<Output = Result<i64>> + use<'q> {
    value(pool, query)
}
