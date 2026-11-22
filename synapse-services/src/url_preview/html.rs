//! HTML text extraction for URL previews.
//!
//! Split out of `url_preview.rs` so the entity decoder — and the single-pass
//! rule it encodes — can be read and tested on its own, and so the parent module
//! stays under the file-size ratchet's ceiling.

/// Extract the text of the document's `<title>` element, entities decoded.
pub(super) fn title_tag(html: &str) -> Option<String> {
    let lowered = html.to_ascii_lowercase();
    let start = lowered.find("<title")?;
    let after_open = start + "<title".len();
    let open_end = after_open + html[after_open..].find('>')?;
    let content_start = open_end + 1;
    let close_offset = lowered[content_start..].find("</title")?;
    let raw = html[content_start..content_start + close_offset].trim();
    (!raw.is_empty()).then(|| decode_entities(raw))
}

/// Decode the entities that actually appear in metadata.
///
/// A full HTML entity table (≈2200 entries) is not worth carrying for preview
/// text; anything else is left as written, which is what a client would show
/// anyway rather than dropping the character.
///
/// Single pass by design: chained `str::replace` calls decode *twice* — the
/// escaped literal `&amp;lt;` (what a page writes to display the text `&lt;`)
/// would come out as `<` instead of `&lt;`. One left-to-right scan consumes each
/// entity at most once, which is what an HTML parser does.
pub(super) fn decode_entities(value: &str) -> String {
    if !value.contains('&') {
        return value.trim().to_string();
    }

    // Longest-first is not needed: each pattern is matched against the original
    // input and they share no prefix, so at most one can match at a position.
    const ENTITIES: [(&str, &str); 7] = [
        ("&amp;", "&"),
        ("&quot;", "\""),
        ("&#x27;", "'"),
        ("&apos;", "'"),
        ("&#39;", "'"),
        ("&lt;", "<"),
        ("&gt;", ">"),
    ];

    let mut decoded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(amp) = rest.find('&') {
        decoded.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        match ENTITIES.iter().find(|(entity, _)| tail.starts_with(*entity)) {
            Some((entity, replacement)) => {
                decoded.push_str(replacement);
                rest = &tail[entity.len()..];
            }
            None => {
                // Not one of ours: keep the `&` verbatim and keep scanning.
                decoded.push('&');
                rest = &tail[1..];
            }
        }
    }
    decoded.push_str(rest);
    decoded.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::decode_entities;

    #[test]
    fn entities_are_decoded_exactly_once() {
        // `&amp;lt;` is how a page displays the literal text `&lt;`. A chained
        // `.replace()` pass decodes that twice into `<`, i.e. a different string;
        // one scan must stop after the first entity. Unknown entities stay as
        // written (a client would show them verbatim).
        assert_eq!(decode_entities("&amp;lt;"), "&lt;");
        assert_eq!(decode_entities("a &amp;amp; b"), "a &amp; b");
        assert_eq!(decode_entities("&unknown; &amp;"), "&unknown; &");
        assert_eq!(decode_entities(" &lt;b&gt; "), "<b>");
        assert_eq!(decode_entities("plain"), "plain");
    }
}
