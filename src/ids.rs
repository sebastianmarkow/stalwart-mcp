//! Ids for collections and items: the DAV href relative to the account's
//! calendar home, in plain text. A collection is `<collection>`, an item
//! `<collection>/<name>` without the `.ics` nearly every name ends in.
//! Contacts are the same below the account's contacts home, with `.vcf`.
//! Decoding refuses anything that would leave the home.
//!
//! The mapping is one to one. A name is written short (`abc` for
//! `abc.ics`) when it ends in `.ics` and what is left is a segment of its
//! own that does not start with the escape character; any other name is
//! written whole after one `~` (`~abc` for `abc`, `~~abc.ics` for
//! `~abc.ics`). So an id that starts with `~` is always a whole name, one
//! that does not is always a short one, and each href has one id. A name
//! has one href in turn: a character is spelled one way (`valid_segment`).

use crate::error::ToolError;

/// Starts an item name that is written whole.
const ESCAPE: char = '~';

/// Longest id taken or given out, in bytes. A name is a few dozen
/// characters; nothing longer is worth a request to Stalwart.
pub const MAX_ID_BYTES: usize = 1024;

/// The ending left out of a short name.
const ENDING: &str = ".ics";

/// Encodes a server-provided `href` under the calendar home `home`.
pub fn encode(home: &str, href: &str) -> Result<String, ToolError> {
    encode_as(home, href, ENDING)
}

/// Decodes a client-provided id to an href under the calendar home `home`.
pub fn decode(home: &str, id: &str) -> Result<String, ToolError> {
    decode_as(home, id, ENDING)
}

/// As `encode`, for a home whose names end in `ending`.
pub(crate) fn encode_as(home: &str, href: &str, ending: &str) -> Result<String, ToolError> {
    let rel = href.strip_prefix(home).ok_or(ToolError::InvalidId)?;
    check_relative(rel)?;
    let (collection, name) = rel.split_once('/').ok_or(ToolError::InvalidId)?;
    let id = match name.strip_suffix(ending) {
        _ if name.is_empty() => collection.to_string(),
        Some(short) if valid_segment(short) && !short.starts_with(ESCAPE) => {
            format!("{collection}/{short}")
        }
        _ => format!("{collection}/{ESCAPE}{name}"),
    };
    // No id is given out that would not be taken back.
    if id.len() > MAX_ID_BYTES {
        return Err(ToolError::InvalidId);
    }
    Ok(id)
}

/// As `decode`, for a home whose names end in `ending`. An id is taken only
/// in the one form `encode_as` writes for its href, and only up to
/// `MAX_ID_BYTES`.
pub(crate) fn decode_as(home: &str, id: &str, ending: &str) -> Result<String, ToolError> {
    if id.len() > MAX_ID_BYTES {
        return Err(ToolError::InvalidId);
    }
    let rel = match id.split_once('/') {
        None => format!("{id}/"),
        Some((collection, name)) => match name.strip_prefix(ESCAPE) {
            Some(whole) => format!("{collection}/{whole}"),
            None => format!("{collection}/{name}{ending}"),
        },
    };
    check_relative(&rel)?;
    let href = format!("{home}{rel}");
    if encode_as(home, &href, ending)? != id {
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

/// The characters that stand for themselves in a segment, next to
/// letters and digits.
const LITERAL: &str = "-._~@+=,!$&'()*;:";

fn literal(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || LITERAL.as_bytes().contains(&byte)
}

/// A path segment as Stalwart writes hrefs: letters, digits and the
/// characters of `LITERAL` as they are, any other byte as `%XX` in upper
/// case, and not a dot segment. Each name has one such spelling: `%XX`
/// for a byte that stands for itself, or in lower case, is refused, so
/// no second id leads to an item.
/// Whitespace is refused: the URL parser trims it, which turned `". "`
/// into a dot segment.
fn valid_segment(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if literal(bytes[at]) {
            at += 1;
            continue;
        }
        let hex = |b: u8| b.is_ascii_digit() || (b'A'..=b'F').contains(&b);
        let encoded = match bytes.get(at..at + 3) {
            Some([b'%', high, low]) if hex(*high) && hex(*low) => {
                u8::from_str_radix(&s[at + 1..at + 3], 16).ok()
            }
            _ => None,
        };
        match encoded {
            Some(byte) if !literal(byte) => at += 3,
            _ => return false,
        }
    }
    !s.is_empty() && !s.trim_end_matches('.').is_empty()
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
            ("default/abc@x.ics", "default/abc@x"),
            ("default/caf%C3%A9.ics", "default/caf%C3%A9"),
            (
                "default/50%25 off.ics".replace(' ', "%20").leak(),
                "default/50%25%20off",
            ),
            ("default/why%3F.ics", "default/why%3F"),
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

    /// A character has one spelling. `%XX` is taken only in upper case
    /// and only for a byte that may not stand for itself, as Stalwart
    /// writes hrefs; any other spelling of a stored name is no id, so it
    /// cannot reach the item, be echoed in a result or be logged.
    #[test]
    fn a_percent_encoded_alias_is_no_id() {
        for id in [
            "default/%70robeabc",
            "default/probe%61bc",
            "%64efault/probeabc",
            "%64efault",
            "default/q%40a",
            "default/q%3Ab",
            "default/q%3ab",
            "default/q%2Bc",
            "default/probe%7Et",
            "default/~probe%7Et",
            "default/q%c3%a4",
            "default/q%C3%a4",
            "default/q%",
            "default/q%4",
            "default/q%G1",
            "default/q%%",
            "default/q%2",
        ] {
            assert_eq!(decode(HOME, id), Err(ToolError::InvalidId), "{id}");
        }
        // Nor does the server make an id of such an href.
        for rel in ["default/q%40a.ics", "%64efault/", "default/q%c3%a4.ics"] {
            assert_eq!(encode(HOME, &href(rel)), Err(ToolError::InvalidId), "{rel}");
        }
    }

    /// The bytes an id stands for, every `%XX` resolved.
    fn bytes_of(id: &str) -> Vec<u8> {
        let raw = id.as_bytes();
        let mut out = Vec::new();
        let mut at = 0;
        while at < raw.len() {
            let hex = (raw[at] == b'%')
                .then(|| raw.get(at + 1..at + 3))
                .flatten()
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            match hex {
                Some(byte) => {
                    out.push(byte);
                    at += 3;
                }
                None => {
                    out.push(raw[at]);
                    at += 1;
                }
            }
        }
        out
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
            const PIECES: [&str; 14] = [
                "~", ".", ".ics", "ics", "..", "~~", "%40", ".ICS", "%25", "%C3%A4", "%c3", "%4",
                "%61", "%20",
            ];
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
        let mut spelled = std::collections::HashMap::new();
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
                // Canonical: no other id spells the same bytes.
                if let Some(other) = spelled.insert(bytes_of(&id), id.clone()) {
                    assert_eq!(other, id, "two spellings of one name");
                }
                // An item's id has one slash and a collection's none.
                assert_eq!(id.matches('/').count(), usize::from(!rel.ends_with('/')));
                items += usize::from(!rel.ends_with('/'));
            }
        }
        assert!(items > 50_000, "{items} valid names generated");
    }

    /// The other way round: whatever text is given as an id either is no
    /// id or is the one id of the href it names, and no two ids spell the
    /// same name with and without `%XX`.
    #[test]
    fn every_text_is_no_id_or_the_one_id_of_its_item() {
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
        // The second set spells `%25` (a percent sign), `%61` (an `a`),
        // `%2F` and `%2E` among others.
        for alphabet in [
            ['a', '~', '.', 'i', 'c', 's', '/', '%'].as_slice(),
            ['a', '~', '.', '/', '%', '2', '5', '6', '1', 'F', 'E'].as_slice(),
        ] {
            let mut ids = 0;
            let mut spelled = std::collections::HashMap::new();
            all(0, &mut Vec::new(), alphabet, &mut |id| {
                let Ok(href) = decode(HOME, id) else {
                    return;
                };
                ids += 1;
                assert!(href.starts_with(HOME), "{id:?} leaves the home: {href}");
                assert_eq!(encode(HOME, &href).as_deref(), Ok(id), "{id:?} for {href}");
                let bytes = bytes_of(id);
                assert!(!bytes.contains(&b'\\'), "{id:?}");
                if let Some(other) = spelled.insert(bytes, id.to_string()) {
                    panic!("{other:?} and {id:?} spell one name");
                }
            });
            assert!(ids > 10_000, "{ids} ids among the texts");
        }
    }

    /// An id has a longest length, in both directions: none longer is
    /// taken, and none longer is given out.
    #[test]
    fn an_id_is_at_most_1024_bytes() {
        let name = |len: usize| "a".repeat(len);
        let longest = format!("default/{}", name(MAX_ID_BYTES - 8));
        assert_eq!(longest.len(), MAX_ID_BYTES);
        assert_eq!(decode(HOME, &longest), Ok(href(&format!("{longest}.ics"))));
        assert_eq!(encode(HOME, &href(&format!("{longest}.ics"))), Ok(longest));
        for id in [
            format!("default/{}", name(MAX_ID_BYTES - 7)),
            format!("default/{}", name(200_000)),
            name(MAX_ID_BYTES + 1),
            format!("default/~{}", name(MAX_ID_BYTES)),
        ] {
            assert_eq!(decode(HOME, &id), Err(ToolError::InvalidId), "{}", id.len());
        }
        let too_long = href(&format!("default/{}.ics", name(MAX_ID_BYTES - 7)));
        assert_eq!(encode(HOME, &too_long), Err(ToolError::InvalidId));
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
