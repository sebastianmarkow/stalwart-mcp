//! Opaque ids for collections and items: base64url of the DAV href relative
//! to the account's calendar home. Decoding refuses anything that would leave
//! the home.

use crate::error::ToolError;

/// Encodes a server-provided `href` under `home`.
pub fn encode(home: &str, href: &str) -> Result<String, ToolError> {
    use base64::Engine;
    let rel = href.strip_prefix(home).ok_or(ToolError::InvalidId)?;
    check_relative(rel)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rel))
}

/// Decodes a client-provided id to an href under `home`.
pub fn decode(home: &str, id: &str) -> Result<String, ToolError> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(id)
        .map_err(|_| ToolError::InvalidId)?;
    let rel = String::from_utf8(bytes).map_err(|_| ToolError::InvalidId)?;
    check_relative(&rel)?;
    Ok(format!("{home}{rel}"))
}

/// A collection (`name/`) or an item in a collection (`name/item`), nothing
/// else: no empty or dot segments, no encoded separators or dots, no query,
/// fragment or backslash. (A `scheme://host/...` value fails the segment
/// count.)
fn check_relative(rel: &str) -> Result<(), ToolError> {
    let lower = rel.to_ascii_lowercase();
    let forbidden = ["%2e", "%2f", "%5c", "?", "#", "\\"];
    if rel.is_empty() || forbidden.iter().any(|f| lower.contains(f)) {
        return Err(ToolError::InvalidId);
    }
    let segments: Vec<&str> = rel.split('/').collect();
    let ok = match segments.as_slice() {
        [collection, ""] => valid_segment(collection),
        [collection, item] => valid_segment(collection) && valid_segment(item),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(ToolError::InvalidId)
    }
}

/// A path segment as Stalwart writes hrefs: printable ASCII from the URI
/// path set (anything else arrives percent-encoded), and not a dot segment.
/// Whitespace is refused: the URL parser trims it, which turned `". "` into
/// a dot segment.
fn valid_segment(s: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-._~%@+=,!$&'()*;:".contains(c);
    !s.is_empty() && s.chars().all(allowed) && !s.trim_end_matches('.').is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    const HOME: &str = "/dav/cal/alice%40example.com/";

    fn raw_id(rel: &str) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rel)
    }

    #[test]
    fn roundtrip_item_and_collection() {
        for href in [
            "/dav/cal/alice%40example.com/default/abc%40x.ics",
            "/dav/cal/alice%40example.com/default/",
            "/dav/cal/alice%40example.com/default/urn:uuid:1.ics",
        ] {
            let id = encode(HOME, href).unwrap();
            assert!(!id.contains('/'), "opaque: {id}");
            assert_eq!(decode(HOME, &id).unwrap(), href);
        }
    }

    #[test]
    fn encode_refuses_href_outside_home() {
        assert_eq!(
            encode(HOME, "/dav/cal/bob%40example.com/default/x.ics"),
            Err(ToolError::InvalidId)
        );
    }

    #[test]
    fn rejects_dotdot() {
        for rel in [
            "../bob%40example.com/default/x.ics",
            "default/../../x",
            "default/%2e%2e/x",
            "default/%2E%2E/x",
        ] {
            assert_eq!(
                decode(HOME, &raw_id(rel)),
                Err(ToolError::InvalidId),
                "{rel}"
            );
        }
    }

    #[test]
    fn rejects_other_principal_and_absolute() {
        for rel in [
            "/dav/cal/bob%40example.com/default/x.ics",
            "https://evil.example/x.ics",
            "//evil.example/x.ics",
            "default%2Fx.ics/../y",
            "default//x.ics",
            "default/x.ics?y=1",
            "default/x.ics#f",
            "",
            "a/b/c.ics",
        ] {
            assert_eq!(
                decode(HOME, &raw_id(rel)),
                Err(ToolError::InvalidId),
                "{rel:?}"
            );
        }
    }

    #[test]
    fn rejects_bad_base64() {
        assert_eq!(decode(HOME, "not base64!"), Err(ToolError::InvalidId));
        assert_eq!(
            decode(
                HOME,
                &base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0xff, 0xfe])
            ),
            Err(ToolError::InvalidId)
        );
    }
    #[test]
    fn rejects_whitespace_and_dot_tricks() {
        for rel in [
            "default/. ",
            "default/.. ",
            " default/x.ics",
            "default/x .ics",
            "default/x.ics ",
            "default/\u{a0}x",
            "default /x.ics",
            "default/x\tics",
        ] {
            assert_eq!(
                decode(HOME, &raw_id(rel)),
                Err(ToolError::InvalidId),
                "{rel:?}"
            );
        }
    }
}
