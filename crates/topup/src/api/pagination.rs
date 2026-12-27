//! Stripe's list parameters: cursor pagination (<https://docs.stripe.com/api/pagination>),
//! `limit` (1 to 100, default 10) and `starting_after` or `ending_before`, an object id of the
//! list; and the `created` range filters.

use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::error::ApiError;
use crate::ids;
pub(crate) use crate::pagination::Page;

/// A `created[gt|gte|lt|lte]=<Unix seconds>` bound (<https://docs.stripe.com/api/events/list>) as a
/// SQL comparison of the stored timestamp, compared at whole seconds as the API shows `created`:
/// `gt` is at or after the next second and `lte` before it. `None` for another parameter.
pub(crate) fn created_bound(
    name: &str,
    value: &str,
) -> Result<Option<(&'static str, DateTime<Utc>)>, ApiError> {
    let (operator, next_second) = match name {
        "created[gt]" => (">=", true),
        "created[gte]" => (">=", false),
        "created[lt]" => ("<", false),
        "created[lte]" => ("<", true),
        _ => return Ok(None),
    };
    let bound = value
        .parse::<i64>()
        .ok()
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .and_then(|at| {
            if next_second {
                at.checked_add_signed(TimeDelta::seconds(1))
            } else {
                Some(at)
            }
        })
        .ok_or_else(|| ApiError::invalid_param(name, format!("{name} must be Unix seconds")))?;
    Ok(Some((operator, bound)))
}

/// Default page size.
const DEFAULT_LIMIT: i64 = 10;
/// Largest page size.
const MAX_LIMIT: i64 = 100;

impl Default for Page {
    fn default() -> Self {
        Self {
            limit: DEFAULT_LIMIT,
            cursor: None,
            before: false,
        }
    }
}

impl Page {
    /// Takes the query parameter `name` when it is a pagination parameter, with cursors that are
    /// ids of `prefix`; `Ok(false)` leaves it to the caller.
    pub(crate) fn accept(
        &mut self,
        name: &str,
        value: &str,
        prefix: &str,
    ) -> Result<bool, ApiError> {
        match name {
            "limit" => {
                self.limit = parse_limit(value)?;
            }
            "starting_after" | "ending_before" => {
                let before = name == "ending_before";
                if self.cursor.is_some() && self.before != before {
                    return Err(both_cursors());
                }
                self.cursor = Some(parse_cursor(name, value, prefix)?);
                self.before = before;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The error for a cursor that names no object of the list.
    pub(crate) fn unknown_cursor(self, object: &str) -> ApiError {
        ApiError::invalid_param(
            if self.before {
                "ending_before"
            } else {
                "starting_after"
            },
            format!("no such {object}"),
        )
    }
}

/// The pagination parameters of a list that refuses both cursors only after every parameter has
/// parsed, where [`Page::accept`] refuses the second cursor at once: the error of another
/// malformed parameter wins.
#[derive(Default)]
pub(crate) struct PageParams {
    limit: Option<i64>,
    starting_after: Option<Uuid>,
    ending_before: Option<Uuid>,
}

impl PageParams {
    /// Takes the query parameter `name`, with cursors that are ids of `prefix`; any but a
    /// pagination parameter is unknown to the list.
    pub(crate) fn parse(&mut self, name: &str, value: &str, prefix: &str) -> Result<(), ApiError> {
        match name {
            "limit" => self.limit = Some(parse_limit(value)?),
            "starting_after" => self.starting_after = Some(parse_cursor(name, value, prefix)?),
            "ending_before" => self.ending_before = Some(parse_cursor(name, value, prefix)?),
            other => {
                return Err(
                    ApiError::unknown_param(format!("unknown parameter {other}")).with_param(other),
                );
            }
        }
        Ok(())
    }

    /// The page the parameters ask for.
    pub(crate) fn page(self) -> Result<Page, ApiError> {
        if self.starting_after.is_some() && self.ending_before.is_some() {
            return Err(both_cursors());
        }
        Ok(Page {
            limit: self.limit.unwrap_or(DEFAULT_LIMIT),
            cursor: self.starting_after.or(self.ending_before),
            before: self.ending_before.is_some(),
        })
    }
}

fn parse_limit(value: &str) -> Result<i64, ApiError> {
    value
        .parse::<i64>()
        .ok()
        .filter(|limit| (1..=MAX_LIMIT).contains(limit))
        .ok_or_else(|| ApiError::invalid_param("limit", "limit must be 1 to 100"))
}

fn parse_cursor(name: &str, value: &str, prefix: &str) -> Result<Uuid, ApiError> {
    let article = if prefix == ids::EVENT { "an" } else { "a" };
    ids::parse(prefix, value)
        .ok_or_else(|| ApiError::invalid_param(name, format!("not {article} {prefix} id")))
}

fn both_cursors() -> ApiError {
    ApiError::bad_request("starting_after and ending_before are mutually exclusive")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_bounds_compare_whole_seconds() -> Result<(), ApiError> {
        let at = |seconds| DateTime::from_timestamp(seconds, 0);
        assert_eq!(
            created_bound("created[gt]", "10")?,
            Some((">=", at(11).unwrap_or_default()))
        );
        assert_eq!(
            created_bound("created[gte]", "10")?,
            Some((">=", at(10).unwrap_or_default()))
        );
        assert_eq!(
            created_bound("created[lt]", "10")?,
            Some(("<", at(10).unwrap_or_default()))
        );
        assert_eq!(
            created_bound("created[lte]", "10")?,
            Some(("<", at(11).unwrap_or_default()))
        );
        assert_eq!(created_bound("limit", "10")?, None);
        assert!(created_bound("created[gt]", "soon").is_err());
        Ok(())
    }

    #[test]
    fn pages_take_a_limit_and_one_cursor() -> Result<(), ApiError> {
        let id = ids::format(ids::TREASURY, Uuid::from_u128(7));
        let mut page = Page::default();
        assert!(page.accept("limit", "3", ids::TREASURY)?);
        assert!(page.accept("ending_before", &id, ids::TREASURY)?);
        assert!(!page.accept("status", "active", ids::TREASURY)?);
        assert_eq!(
            page,
            Page {
                limit: 3,
                cursor: Some(Uuid::from_u128(7)),
                before: true,
            }
        );
        assert!(page.accept("starting_after", &id, ids::TREASURY).is_err());
        assert!(
            Page::default()
                .accept("limit", "101", ids::TREASURY)
                .is_err()
        );
        assert!(
            Page::default()
                .accept("starting_after", "key_1", ids::TREASURY)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn page_params_refuse_both_cursors_last() -> Result<(), ApiError> {
        let id = ids::format(ids::EVENT, Uuid::from_u128(7));
        let mut params = PageParams::default();
        params.parse("ending_before", &id, ids::EVENT)?;
        params.parse("starting_after", &id, ids::EVENT)?;
        assert!(params.parse("status", "active", ids::EVENT).is_err());
        assert!(params.page().is_err());

        let mut params = PageParams::default();
        params.parse("ending_before", &id, ids::EVENT)?;
        assert_eq!(
            params.page()?,
            Page {
                limit: DEFAULT_LIMIT,
                cursor: Some(Uuid::from_u128(7)),
                before: true,
            }
        );
        Ok(())
    }
}
