//! Ids for collections and items: the DAV href relative to the account's
//! calendar home, in plain text. A collection is `<collection>`, an item
//! `<collection>/<name>` without the `.ics` nearly every name ends in.
//! Decoding refuses anything that would leave the home.
//!
//! The mapping is one to one. A name is written short (`abc` for
//! `abc.ics`) when it ends in `.ics` and what is left is a segment of its
//! own that does not start with the escape character; any other name is
//! written whole after one `~` (`~abc` for `abc`, `~~abc.ics` for
//! `~abc.ics`). So an id that starts with `~` is always a whole name, one
//! that does not is always a short one, and each href has one id.

use crate::error::ToolError;

/// Starts an item name that is written whole.
const ESCAPE: char = '~';

/// The ending left out of a short name.
const ENDING: &str = ".ics";

/// Encodes a server-provided `href` under `home`.
pub fn encode(home: &str, href: &str) -> Result<String, ToolError> {
    let rel = href.strip_prefix(home).ok_or(ToolError::InvalidId)?;
    check_relative(rel)?;
    let (collection, name) = rel.split_once('/').ok_or(ToolError::InvalidId)?;
    if name.is_empty() {
        return Ok(collection.to_string());
    }
    Ok(match name.strip_suffix(ENDING) {
        Some(short) if valid_segment(short) && !short.starts_with(ESCAPE) => {
            format!("{collection}/{short}")
        }
        _ => format!("{collection}/{ESCAPE}{name}"),
    })
}

/// Decodes a client-provided id to an href under `home`. An id is taken
/// only in the one form `encode` writes for its href.
pub fn decode(home: &str, id: &str) -> Result<String, ToolError> {
    let rel = match id.split_once('/') {
        None => format!("{id}/"),
        Some((collection, name)) => match name.strip_prefix(ESCAPE) {
            Some(whole) => format!("{collection}/{whole}"),
            None => format!("{collection}/{name}{ENDING}"),
        },
    };
    check_relative(&rel)?;
    let href = format!("{home}{rel}");
    if encode(home, &href)? != id {
        return Err(ToolError::InvalidId);
    }
    Ok(href)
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

    const HOME: &str = "/dav/cal/alice%40example.com/";

    fn href(rel: &str) -> String {
        format!("{HOME}{rel}")
    }

    /// An id is the path below the calendar home as it reads, without the
    /// `.ics` every item of this server and of most apps ends in.
    #[test]
    fn an_id_is_the_collection_and_the_name_in_plain_text() {
        for (rel, id) in [
            ("default/", "default"),
            ("default/abc.ics", "default/abc"),
            ("default/abc%40x.ics", "default/abc%40x"),
            ("default/urn:uuid:1.ics", "default/urn:uuid:1"),
            ("work/Kq3ZxP0aB7tY.ics", "work/Kq3ZxP0aB7tY"),
            ("work.ics/a.b.ics", "work.ics/a.b"),
        ] {
            assert_eq!(encode(HOME, &href(rel)).as_deref(), Ok(id), "{rel}");
            assert_eq!(decode(HOME, id), Ok(href(rel)), "{id}");
        }
    }

    /// A name that does not end in `.ics`, or whose short form would read
    /// as something else, is written whole after the escape character.
    #[test]
    fn a_name_without_the_ending_is_escaped() {
        for (rel, id) in [
            ("default/abc", "default/~abc"),
            ("default/abc.ICS", "default/~abc.ICS"),
            ("default/abc.ics.bak", "default/~abc.ics.bak"),
            ("default/~abc.ics", "default/~~abc.ics"),
            ("default/~abc", "default/~~abc"),
            ("default/~", "default/~~"),
            ("default/.ics", "default/~.ics"),
            ("default/..ics", "default/~..ics"),
            ("default/...ics", "default/~...ics"),
            ("default/abc.ics.ics", "default/abc.ics"),
            ("~home/x.ics", "~home/x"),
        ] {
            assert_eq!(encode(HOME, &href(rel)).as_deref(), Ok(id), "{rel}");
            assert_eq!(decode(HOME, id), Ok(href(rel)), "{id}");
        }
    }

    /// One id per item: a second spelling of a name is no id.
    #[test]
    fn an_item_has_one_id() {
        for id in [
            "default/~abc.ics",
            "default/",
            "default/.",
            "default/..",
            "default/~.",
            "default/~..",
            "default/~",
        ] {
            assert_eq!(decode(HOME, id), Err(ToolError::InvalidId), "{id}");
        }
    }

    /// A tiny generator (xorshift), so the test needs no crate and runs
    /// the same every time.
    struct Gen(u64);

    impl Gen {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        /// A segment of the characters `valid_segment` allows, with the
        /// escape character, dots and the ending more often than chance.
        fn segment(&mut self) -> String {
            const ALL: &[u8] = b"abcxyzABCXYZ0189-._~%@+=,!$&'()*;:";
            const PIECES: [&str; 8] = ["~", ".", ".ics", "ics", "..", "~~", "%40", ".ICS"];
            let mut out = String::new();
            for _ in 0..self.below(7) {
                if self.below(3) == 0 {
                    out.push_str(PIECES[self.below(PIECES.len())]);
                } else {
                    out.push(ALL[self.below(ALL.len())] as char);
                }
            }
            if self.below(3) == 0 {
                out.push_str(".ics");
            }
            out
        }
    }

    /// decode(encode(href)) == href for every valid href, and no two
    /// hrefs share an id.
    #[test]
    fn every_valid_name_maps_to_an_id_and_back() {
        let mut generate = Gen(0x9e37_79b9_7f4a_7c15);
        let mut seen = std::collections::HashMap::new();
        let mut items = 0;
        for _ in 0..200_000 {
            let (collection, name) = (generate.segment(), generate.segment());
            for rel in [format!("{collection}/{name}"), format!("{collection}/")] {
                if check_relative(&rel).is_err() {
                    continue;
                }
                let href = href(&rel);
                let id = encode(HOME, &href).unwrap_or_else(|_| panic!("{rel:?} has no id"));
                assert_eq!(decode(HOME, &id), Ok(href.clone()), "{rel:?} as {id:?}");
                if let Some(other) = seen.insert(id.clone(), href.clone()) {
                    assert_eq!(other, href, "{id:?} is the id of two items");
                }
                // An item's id has one slash and a collection's none.
                assert_eq!(id.matches('/').count(), usize::from(!rel.ends_with('/')));
                items += usize::from(!rel.ends_with('/'));
            }
        }
        assert!(items > 50_000, "{items} valid names generated");
    }

    /// The other way round: whatever text is given as an id either is no
    /// id or is the one id of the href it names.
    #[test]
    fn every_text_is_no_id_or_the_one_id_of_its_item() {
        let alphabet = ['a', '~', '.', 'i', 'c', 's', '/', '%'];
        let mut ids = 0;
        let mut text = Vec::new();
        // Every text of up to six of these characters.
        fn all(at: usize, text: &mut Vec<char>, alphabet: &[char], check: &mut dyn FnMut(&str)) {
            check(&text.iter().collect::<String>());
            if at == 6 {
                return;
            }
            for c in alphabet {
                text.push(*c);
                all(at + 1, text, alphabet, check);
                text.pop();
            }
        }
        all(0, &mut text, &alphabet, &mut |id| {
            let Ok(href) = decode(HOME, id) else {
                return;
            };
            ids += 1;
            assert!(href.starts_with(HOME), "{id:?} leaves the home: {href}");
            assert_eq!(encode(HOME, &href).as_deref(), Ok(id), "{id:?} for {href}");
        });
        assert!(ids > 10_000, "{ids} ids among the texts");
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
        for id in [
            "../bob%40example.com/default/x.ics",
            "../bob%40example.com/default/x",
            "default/../../x",
            "default/%2e%2e/x",
            "default/%2E%2E/x",
            "default/~..",
            "default/~%2e%2e",
            "default/~../x",
            "..",
            "../x",
            "%2e%2e/x",
            "./x",
            ".",
        ] {
            assert_eq!(decode(HOME, id), Err(ToolError::InvalidId), "{id}");
        }
    }

    #[test]
    fn rejects_other_principal_and_absolute() {
        for id in [
            "/dav/cal/bob%40example.com/default/x.ics",
            "/dav/cal/bob%40example.com/default/x",
            "https://evil.example/x.ics",
            "//evil.example/x.ics",
            "//evil.example/x",
            "default%2Fx.ics/../y",
            "default%2Fx",
            "default//x.ics",
            "default//x",
            "default/x.ics?y=1",
            "default/x?y=1",
            "default/x.ics#f",
            "default/x#f",
            "default/~x?y",
            "default\\x",
            "default/x%5Cy",
            "",
            "/",
            "/x",
            "a/b/c.ics",
            "a/b/c",
            "a/~b/c",
        ] {
            assert_eq!(decode(HOME, id), Err(ToolError::InvalidId), "{id:?}");
        }
    }

    /// A 0.2.0 id (base64url of the path) names no item: it reads as a
    /// collection of that name, which the account does not have.
    #[test]
    fn an_id_of_0_2_0_is_no_item() {
        use base64::Engine;
        let old = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("default/abc.ics");
        assert_eq!(decode(HOME, &old), Ok(href(&format!("{old}/"))));
        // Not text either.
        assert_eq!(decode(HOME, "not an id!"), Err(ToolError::InvalidId));
        assert_eq!(decode(HOME, "default/\u{ff}"), Err(ToolError::InvalidId));
    }

    #[test]
    fn rejects_whitespace_and_dot_tricks() {
        for id in [
            "default/. ",
            "default/.. ",
            " default/x.ics",
            " default/x",
            "default/x .ics",
            "default/x ",
            "default/x.ics ",
            "default/\u{a0}x",
            "default /x.ics",
            "default /x",
            "default/x\tics",
            "default/~x y",
            "default/x\n",
        ] {
            assert_eq!(decode(HOME, id), Err(ToolError::InvalidId), "{id:?}");
        }
    }
}
