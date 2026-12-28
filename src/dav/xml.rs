//! Minimal namespace-aware XML tree for WebDAV multistatus responses.

use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;

pub const DAV: &str = "DAV:";
pub const CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
pub const CARDDAV: &str = "urn:ietf:params:xml:ns:carddav";

#[derive(Debug, Default, Clone)]
pub struct Element {
    pub ns: String,
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Element>,
}

impl Element {
    pub fn is(&self, ns: &str, name: &str) -> bool {
        self.ns == ns && self.name == name
    }

    pub fn child(&self, ns: &str, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.is(ns, name))
    }

    pub fn children_named<'a>(
        &'a self,
        ns: &'a str,
        name: &'a str,
    ) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.is(ns, name))
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("malformed XML: {0}")]
pub struct XmlError(String);

fn entity(name: &str) -> Option<String> {
    let c = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let num = name.strip_prefix('#')?;
            let code = match num.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => num.parse().ok()?,
            };
            char::from_u32(code)?
        }
    };
    Some(c.to_string())
}

/// Parses a document into its root element.
pub fn parse(doc: &str) -> Result<Element, XmlError> {
    let err = |e: &dyn std::fmt::Display| XmlError(e.to_string());
    let mut reader = NsReader::from_str(doc);
    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    loop {
        let (resolved, event) = reader.read_resolved_event().map_err(|e| err(&e))?;
        let ns = match resolved {
            ResolveResult::Bound(ns) => ns.as_ref().to_string(),
            _ => String::new(),
        };
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let mut el = Element {
                    ns,
                    name: e.local_name().as_ref().to_string(),
                    ..Element::default()
                };
                for a in e.attributes().flatten() {
                    let key = a.key.local_name().as_ref().to_string();
                    let value = a
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map_err(|e| err(&e))?
                        .into_owned();
                    el.attrs.push((key, value));
                }
                if matches!(event, Event::Empty(_)) {
                    match stack.last_mut() {
                        Some(parent) => parent.children.push(el),
                        None => root = Some(el),
                    }
                } else {
                    stack.push(el);
                }
            }
            Event::End(_) => {
                let el = stack
                    .pop()
                    .ok_or_else(|| XmlError("unbalanced end tag".into()))?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(el),
                    None => root = Some(el),
                }
            }
            Event::Text(t) => {
                if let Some(el) = stack.last_mut() {
                    el.text.push_str(&t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(el) = stack.last_mut() {
                    el.text.push_str(&t.into_inner());
                }
            }
            Event::GeneralRef(r) => {
                let name = r.xml10_content();
                let text =
                    entity(&name).ok_or_else(|| XmlError(format!("unknown entity &{name};")))?;
                if let Some(el) = stack.last_mut() {
                    el.text.push_str(&text);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    root.ok_or_else(|| XmlError("no root element".into()))
}

/// One `<D:response>` of a multistatus: its href and the properties that
/// came back with status 200.
#[derive(Debug, Clone)]
pub struct DavResponse {
    pub href: String,
    pub props: Vec<Element>,
    /// A status on the response itself (e.g. 507 when Stalwart cut the
    /// result at its `maxResults` limit).
    pub status: Option<u16>,
}

impl DavResponse {
    pub fn prop(&self, ns: &str, name: &str) -> Option<&Element> {
        self.props.iter().find(|p| p.is(ns, name))
    }
}

pub fn multistatus(doc: &str) -> Result<Vec<DavResponse>, XmlError> {
    let root = parse(doc)?;
    if !root.is(DAV, "multistatus") {
        return Err(XmlError("not a multistatus".into()));
    }
    let mut out = Vec::new();
    for resp in root.children_named(DAV, "response") {
        let href = resp
            .child(DAV, "href")
            .map(|h| h.text.trim().to_string())
            .ok_or_else(|| XmlError("response without href".into()))?;
        let mut props = Vec::new();
        for ps in resp.children_named(DAV, "propstat") {
            let ok = ps
                .child(DAV, "status")
                .is_some_and(|s| s.text.split_whitespace().nth(1) == Some("200"));
            if let (true, Some(prop)) = (ok, ps.child(DAV, "prop")) {
                props.extend(prop.children.iter().cloned());
            }
        }
        let status = resp
            .child(DAV, "status")
            .and_then(|st| st.text.split_whitespace().nth(1)?.parse().ok());
        out.push(DavResponse {
            href,
            props,
            status,
        });
    }
    Ok(out)
}

/// The precondition a DAV error body names (`<D:error><C:valid-calendar-data/>`
/// → `valid-calendar-data`), if the body is one.
pub fn error_condition(body: &str) -> Option<String> {
    let root = parse(body).ok()?;
    if !root.is(DAV, "error") {
        return None;
    }
    root.children.first().map(|c| c.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME_DEPTH1: &str = r#"<?xml version="1.0" encoding="UTF-8"?><D:multistatus xmlns:D="DAV:" xmlns:A="urn:ietf:params:xml:ns:caldav" xmlns:E="http://apple.com/ns/ical/"><D:response><D:href>/dav/cal/alice%40example.com/errands/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><A:calendar/></D:resourcetype><D:displayname>Errands &amp; more</D:displayname><E:calendar-color>#FF2968FF</E:calendar-color><A:supported-calendar-component-set><A:comp name="VTODO"/></A:supported-calendar-component-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat><D:propstat><D:prop><getctag xmlns="DAV:"/></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat></D:response></D:multistatus>"#;

    #[test]
    fn multistatus_resolves_namespaces_not_prefixes() {
        let r = &multistatus(HOME_DEPTH1).unwrap()[0];
        assert_eq!(r.href, "/dav/cal/alice%40example.com/errands/");
        assert!(
            r.prop(DAV, "resourcetype")
                .unwrap()
                .child(CALDAV, "calendar")
                .is_some()
        );
        // A property of a namespace this server does not ask for.
        let apple = "http://apple.com/ns/ical/";
        assert_eq!(r.prop(apple, "calendar-color").unwrap().text, "#FF2968FF");
        let comps: Vec<_> = r
            .prop(CALDAV, "supported-calendar-component-set")
            .unwrap()
            .children_named(CALDAV, "comp")
            .filter_map(|c| c.attr("name"))
            .collect();
        assert_eq!(comps, ["VTODO"]);
    }

    #[test]
    fn entities_are_resolved() {
        let r = &multistatus(HOME_DEPTH1).unwrap()[0];
        assert_eq!(r.prop(DAV, "displayname").unwrap().text, "Errands & more");
    }

    #[test]
    fn props_with_non_200_status_are_dropped() {
        let r = &multistatus(HOME_DEPTH1).unwrap()[0];
        assert!(r.prop(DAV, "getctag").is_none());
    }

    #[test]
    fn calendar_data_text_keeps_line_breaks_and_cdata() {
        let doc = "<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\"><D:response><D:href>/x</D:href><D:propstat><D:prop><C:calendar-data>BEGIN:VCALENDAR&#13;\nSUMMARY:a &lt;b&gt;&#13;\n<![CDATA[X:1]]></C:calendar-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>";
        let r = &multistatus(doc).unwrap()[0];
        assert_eq!(
            r.prop(CALDAV, "calendar-data").unwrap().text,
            "BEGIN:VCALENDAR\r\nSUMMARY:a <b>\r\nX:1"
        );
    }

    #[test]
    fn response_level_status_is_kept() {
        let doc = r#"<D:multistatus xmlns:D="DAV:"><D:response><D:href>/x/a.ics</D:href><D:propstat><D:prop><D:getetag>"1"</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:response><D:href>/x/</D:href><D:status>HTTP/1.1 507 Insufficient Storage</D:status><D:error><D:number-of-matches-within-limits/></D:error></D:response></D:multistatus>"#;
        let r = multistatus(doc).unwrap();
        assert_eq!(r[0].status, None);
        assert_eq!(r[1].status, Some(507));
    }

    #[test]
    fn rejects_non_multistatus() {
        assert!(multistatus("<html/>").is_err());
        assert!(multistatus("not xml <").is_err());
    }
}
