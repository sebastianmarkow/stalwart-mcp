//! Turns the text parts of a message into the plain text a tool returns:
//! HTML is reduced to text, parts are joined, the result is cut.

use mail_parser::decoders::html::html_to_text;

/// One text body part as Stalwart returned it.
pub struct Part<'a> {
    /// Media type of the part, e.g. `text/plain` or `text/html`.
    pub content_type: &'a str,
    pub value: &'a str,
    /// Stalwart cut the value (`isTruncated`).
    pub truncated: bool,
}

/// The text of a message body.
#[derive(Debug, PartialEq, Eq)]
pub struct Body {
    pub text: String,
    /// `"plain"`, `"html"` (at least one part was converted from HTML) or
    /// `"none"` (the message has no text part).
    pub source: &'static str,
    /// The text was cut here, or a part arrived cut.
    pub truncated: bool,
}

fn is_html(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("text/html"))
}

/// Text parts looked at per message; a message with more is cut there.
pub const MAX_PARTS: usize = 20;

/// The body text of the given parts: each HTML part reduced to text (no
/// markup, scripts or styles; link targets are dropped; text hidden with CSS
/// stays), other parts as they are, joined by a blank line and cut to
/// `max_chars` characters. Parts after the cut, or after the first
/// `MAX_PARTS`, are not converted.
pub fn body(parts: &[Part], max_chars: usize) -> Body {
    let mut source = if parts.is_empty() { "none" } else { "plain" };
    let mut text = String::new();
    let mut truncated = false;
    let mut chars = 0;
    for (i, part) in parts.iter().enumerate() {
        if i == MAX_PARTS || (i > 0 && chars >= max_chars) {
            truncated = true;
            break;
        }
        if i > 0 {
            text.push_str("\n\n");
        }
        if is_html(part.content_type) {
            source = "html";
            text.push_str(html_to_text(part.value).trim());
        } else {
            text.push_str(part.value);
        }
        truncated |= part.truncated;
        chars = text.chars().count();
    }
    if let Some((cut, _)) = text.char_indices().nth(max_chars) {
        text.truncate(cut);
        truncated = true;
    }
    Body {
        text,
        source,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(value: &str) -> Part<'_> {
        Part {
            content_type: "text/plain",
            value,
            truncated: false,
        }
    }

    fn html(value: &str) -> Part<'_> {
        Part {
            content_type: "text/html",
            value,
            truncated: false,
        }
    }

    #[test]
    fn plain_part_is_kept() {
        let b = body(&[plain("Hello,\r\n\r\n  indented <not a tag>\r\n")], 1000);
        assert_eq!(b.text, "Hello,\r\n\r\n  indented <not a tag>\r\n");
        assert_eq!(b.source, "plain");
        assert!(!b.truncated);
    }

    #[test]
    fn html_becomes_text_without_tags() {
        let page = "<html><head><title>Titleword</title>\
            <style>.promo { color: red; } /* stylemarker */</style>\
            <script>var x = \"scriptmarker\";</script></head><body>\
            <style>p { margin: 0 } /* bodystyle */</style>\
            <script>alert('bodyscript')</script>\
            <!-- commentmarker -->\
            <h1>Quokka news</h1>\
            <p>The <b>quokka</b> colony is &quot;thriving&quot; &amp; well.</p>\
            <p>Read <a href=\"https://www.example.org/digest/42\">the digest page</a>.</p>\
            <p style=\"display:none\">hiddenmarker</p>\
            </body></html>";
        let b = body(&[html(page)], 10_000);
        assert_eq!(b.source, "html");
        assert!(!b.truncated);
        let t = &b.text;
        assert!(!t.contains('<') && !t.contains('>'), "{t}");
        for visible in [
            "Quokka news",
            "The quokka colony is \"thriving\" & well.",
            "the digest page",
        ] {
            assert!(t.contains(visible), "{visible:?} missing in {t:?}");
        }
        for gone in [
            "stylemarker",
            "scriptmarker",
            "bodystyle",
            "bodyscript",
            "commentmarker",
            "Titleword",
            "color",
            "alert",
        ] {
            assert!(!t.contains(gone), "{gone:?} in {t:?}");
        }
        // What the library does, recorded: link targets are dropped (only the
        // link text stays), and text hidden with CSS is kept.
        assert!(!t.contains("example.org"), "{t}");
        assert!(!t.contains("href"), "{t}");
        assert!(t.contains("hiddenmarker"), "{t}");
        // Paragraph ends become line breaks.
        assert!(t.contains("well.\n"), "{t:?}");
    }

    #[test]
    fn html_type_is_matched_without_case_or_parameters() {
        for content_type in ["TEXT/HTML", "text/html; charset=utf-8", " text/html "] {
            let b = body(
                &[Part {
                    content_type,
                    value: "<p>one</p>",
                    truncated: false,
                }],
                100,
            );
            assert_eq!(b.source, "html", "{content_type:?}");
            assert_eq!(b.text, "one");
        }
    }

    #[test]
    fn parts_are_joined() {
        let b = body(&[plain("first"), plain("second")], 100);
        assert_eq!(b.text, "first\n\nsecond");
        assert_eq!(b.source, "plain");
        // One converted part makes the whole body "html".
        let mixed = body(&[plain("first"), html("<p>second</p>")], 100);
        assert_eq!(mixed.text, "first\n\nsecond");
        assert_eq!(mixed.source, "html");
    }

    #[test]
    fn cut_is_on_character_boundary() {
        let b = body(&[plain("Grüße aus Zürich 日本語")], 4);
        assert_eq!(b.text, "Grüß");
        assert!(b.truncated);
        let cjk = body(&[plain("日本語のメール")], 3);
        assert_eq!(cjk.text, "日本語");
        assert!(cjk.truncated);
    }

    #[test]
    fn cut_sets_truncated() {
        assert!(!body(&[plain("abcd")], 4).truncated);
        let cut = body(&[plain("abcde")], 4);
        assert_eq!(cut.text, "abcd");
        assert!(cut.truncated);
        let empty = body(&[plain("abcde")], 0);
        assert_eq!(empty.text, "");
        assert!(empty.truncated);
        // A part Stalwart already cut counts, even when it fits.
        let arrived_cut = body(
            &[Part {
                content_type: "text/plain",
                value: "ab",
                truncated: true,
            }],
            100,
        );
        assert_eq!(arrived_cut.text, "ab");
        assert!(arrived_cut.truncated);
    }

    #[test]
    fn only_the_first_parts_are_converted() {
        let many: Vec<Part> = (0..MAX_PARTS + 5).map(|_| html("<p>x</p>")).collect();
        let b = body(&many, 10_000);
        assert_eq!(b.text.matches('x').count(), MAX_PARTS);
        assert!(b.truncated, "parts were left out");
        let exactly: Vec<Part> = (0..MAX_PARTS).map(|_| plain("x")).collect();
        assert!(!body(&exactly, 10_000).truncated);
    }

    #[test]
    fn parts_after_the_cut_are_not_looked_at() {
        // The second part is never converted once the first fills the body.
        let b = body(&[plain("abcdef"), html("<p>later</p>")], 4);
        assert_eq!(b.text, "abcd");
        assert_eq!(b.source, "plain", "the HTML part was not used");
        assert!(b.truncated);
        // A part that only just fits still leaves the next one out.
        let exact = body(&[plain("abcd"), plain("later")], 4);
        assert_eq!(exact.text, "abcd");
        assert!(exact.truncated);
    }

    #[test]
    fn no_parts_is_none() {
        let b = body(&[], 100);
        assert_eq!(b.text, "");
        assert_eq!(b.source, "none");
        assert!(!b.truncated);
    }

    #[test]
    fn broken_html_does_not_panic() {
        for input in [
            "<",
            ">",
            "<p",
            "&",
            "&;",
            "&#;",
            "&#xZZ;",
            "&#1114112;",
            "&amp",
            "ü&ü;ü<ü>ü",
            "<!--",
            "<!-- -- >",
            "<script>",
            "</p></p>",
            "a<b>c&d;e<",
            "日本<br>語&nbsp;x",
            "<a href=\"x>y\">z</a>",
            "\u{0}\u{1}<\u{0}>",
        ] {
            let b = body(&[html(input)], 100);
            assert_eq!(b.source, "html", "{input:?}");
        }
    }
}
