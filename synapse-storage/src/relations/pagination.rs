/// Parse a keyset pagination cursor of the form `<ordering key>:<event_id>`.
///
/// The ordering key is the column [`get_relations`] sorts on
/// ([`OrderedEventRelation::stream_ordering`]). Matrix event IDs always start
/// with `$`, so the leading segment before the first `:` can only be the key
/// when it parses as `i64`; anything else is not a cursor this server issued.
/// Returns `None` for such malformed tokens; callers treat them as "no cursor"
/// rather than paginating on a half-understood token.
pub fn parse_keyset_cursor(from: &str) -> Option<(i64, String)> {
    let (ts_str, eid) = from.split_once(':')?;
    let ts = ts_str.parse::<i64>().ok()?;
    Some((ts, eid.to_string()))
}

/// Encode a keyset cursor from a relation row's ordering columns.
///
/// Used by the service layer to build `next_batch` / `prev_batch` tokens that
/// `get_relations` can later parse via [`parse_keyset_cursor`]. The first
/// component is the row's ordering key, i.e.
/// [`OrderedEventRelation::stream_ordering`] (topological order), not
/// necessarily the event's `origin_server_ts`.
pub fn encode_keyset_cursor(ordering_key: i64, event_id: &str) -> String {
    format!("{ordering_key}:{event_id}")
}
