//! Newest-first pages of objects around a cursor object, Stripe's cursor pagination
//! (<https://docs.stripe.com/api/pagination>).

use chrono::{DateTime, Utc};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

/// A page request: its size, and the object it starts after (or, with `before`, ends before).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Page {
    /// At most this many objects.
    pub limit: i64,
    /// The cursor object's id.
    pub cursor: Option<Uuid>,
    /// Whether `cursor` is `ending_before`.
    pub before: bool,
}

impl Page {
    /// Ends `query` with this page of its rows, ordered by the columns `created_at` and `id`:
    /// those past `cursor`, the cursor object's values of these columns, and one row more than the
    /// page, which [`Self::cut`] takes off.
    pub fn select(
        self,
        query: &mut QueryBuilder<Postgres>,
        [created_at, id]: [&'static str; 2],
        cursor: Option<(DateTime<Utc>, Uuid)>,
    ) {
        let (past, order) = if self.before {
            (">", "ASC")
        } else {
            ("<", "DESC")
        };
        if let Some((cursor_created_at, cursor_id)) = cursor {
            query
                .push(format_args!(" AND ({created_at}, {id}) {past} ("))
                .push_bind(cursor_created_at)
                .push(", ")
                .push_bind(cursor_id)
                .push(")");
        }
        query
            .push(format_args!(
                " ORDER BY {created_at} {order}, {id} {order} LIMIT "
            ))
            .push_bind(self.limit.saturating_add(1));
    }

    /// Cuts the extra row and puts a page before the cursor back in order; returns whether more
    /// objects follow in the direction of the page.
    pub fn cut<T>(self, rows: &mut Vec<T>) -> bool {
        let limit = usize::try_from(self.limit).unwrap_or(usize::MAX);
        let has_more = rows.len() > limit;
        rows.truncate(limit);
        if self.before {
            rows.reverse();
        }
        has_more
    }
}
