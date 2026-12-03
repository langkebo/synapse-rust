//! Single implementation of page-parameter normalisation (RD-3).
//!
//! Every paginated endpoint used to spell out its own
//! `limit.unwrap_or(DEFAULT).clamp(1, MAX)` / `from.unwrap_or(0).max(0)`
//! expression. Besides being duplicated, the copies disagreed on defaults and
//! caps, so the same request meant different things on different routes.
//!
//! The two helpers below are the only place the *rule* lives: callers keep
//! their own `DEFAULT` / `MAX` constants (those are per-endpoint contract) but
//! share the absent / non-positive / oversized handling.

/// Normalise a caller-supplied page `limit`.
///
/// - `None` → `default`
/// - `< 1` → `1`
/// - `> max` → `max`
///
/// The returns are all `i64` because every Matrix pagination parameter is an
/// integer; callers that store the value as another width cast at the call site.
pub fn clamp_page_limit(limit: Option<i64>, default: i64, max: i64) -> i64 {
    limit.unwrap_or(default).clamp(1, max)
}

/// Normalise a caller-supplied page offset (`from`).
///
/// `None` and negative values both mean "start at the beginning", matching the
/// inclusive `from` semantics of the Matrix pagination endpoints.
pub fn clamp_page_offset(offset: Option<i64>) -> i64 {
    offset.unwrap_or(0).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_limit_uses_default() {
        assert_eq!(clamp_page_limit(None, 100, 500), 100);
    }

    #[test]
    fn non_positive_limit_is_raised_to_one() {
        assert_eq!(clamp_page_limit(Some(0), 100, 500), 1);
        assert_eq!(clamp_page_limit(Some(-7), 100, 500), 1);
    }

    #[test]
    fn oversized_limit_is_capped() {
        assert_eq!(clamp_page_limit(Some(10_000), 100, 500), 500);
    }

    #[test]
    fn in_range_limit_is_kept() {
        assert_eq!(clamp_page_limit(Some(42), 100, 500), 42);
    }

    #[test]
    fn offset_normalisation() {
        assert_eq!(clamp_page_offset(None), 0);
        assert_eq!(clamp_page_offset(Some(-3)), 0);
        assert_eq!(clamp_page_offset(Some(17)), 17);
    }
}
