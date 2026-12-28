//! A contact as the tools show it, and a change to it as an edit of its
//! vCard. Nothing here asks Stalwart.
//!
//! What a result shows is bounded so that the largest contact fits the
//! result budget: `LIST_MAX` entries of a list, `TEXT_CHARS` characters of
//! a field, `NOTE_CHARS` of the note. What a tool writes has the same
//! bounds, so nothing is written that cannot be read back. What was read
//! can always be given back: it is compared with what is shown before any
//! rule for new text applies, and is no change.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use super::vcard::{Card, Prop, unescape};
use crate::content_lines::escape;
use crate::error::ToolError;
use crate::text::{cut, has_invisible, is_address, strip_invisible};
use crate::tools::mail_write::unprintable;

/// Entries of one list: addresses of each kind, links.
pub(super) const LIST_MAX: usize = 20;
/// Characters of one field.
pub(super) const TEXT_CHARS: usize = 150;
/// Characters of the note.
pub(super) const NOTE_CHARS: usize = 7_000;

/// Lines of a card that a result shows, or that say nothing about the
/// person. `other_fields` names every other one.
const KNOWN: [&str; 23] = [
    "BEGIN",
    "END",
    "VERSION",
    "PRODID",
    "UID",
    "REV",
    "CREATED",
    "LANGUAGE",
    "KIND",
    "X-ADDRESSBOOKSERVER-KIND",
    "X-ABSHOWAS",
    "X-ABLABEL",
    "X-ABADR",
    "N",
    "FN",
    "NICKNAME",
    "ORG",
    "TITLE",
    "EMAIL",
    "TEL",
    "ADR",
    "URL",
    "NOTE",
];

/// The parts of `N` by their place in it, and the order a name is written
/// out in.
const SURNAME: usize = 0;
const GIVEN: usize = 1;
const MIDDLE: usize = 2;
const PREFIX: usize = 3;
const SUFFIX: usize = 4;
const WRITTEN: [usize; 5] = [PREFIX, GIVEN, MIDDLE, SURNAME, SUFFIX];

/// The labels that are types of a line: (word, type, only for phones). Any
/// other label is the user's own text, in a line next to it.
const LABELS: [(&str, &str, bool); 4] = [
    ("home", "HOME", false),
    ("work", "WORK", false),
    ("mobile", "CELL", true),
    ("fax", "FAX", true),
];
/// The types a new label replaces. An iPhone has a type of its own.
const LABEL_TYPES: [&str; 5] = ["HOME", "WORK", "CELL", "FAX", "IPHONE"];

/// The year Apple's address books store for a birthday without one, and
/// the parameter that says so.
const APPLE_NO_YEAR: &str = "1604";
const APPLE_OMIT_YEAR: &str = "X-APPLE-OMIT-YEAR";

/// What a contact is to become. A field left out stays as it is; an empty
/// one is removed.
#[derive(Default)]
pub(super) struct Fields {
    pub(super) given_name: Option<String>,
    pub(super) surname: Option<String>,
    pub(super) organization: Option<String>,
    pub(super) department: Option<String>,
    pub(super) job_title: Option<String>,
    pub(super) emails: Option<Vec<Email>>,
    pub(super) phones: Option<Vec<Phone>>,
    pub(super) addresses: Option<Vec<Address>>,
    pub(super) birthday: Option<String>,
    pub(super) note: Option<String>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Email {
    /// The address, e.g. bob@example.com.
    address: String,
    /// home, work, or a label of your own.
    label: Option<String>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Phone {
    /// The number, best with its country code: +49 170 1234567.
    number: String,
    /// home, work, mobile, fax, two of them ("work mobile"), or a label of
    /// your own.
    label: Option<String>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Address {
    /// Street and house number; more lines are separated by line feeds.
    street: Option<String>,
    postcode: Option<String>,
    city: Option<String>,
    /// State or province.
    region: Option<String>,
    country: Option<String>,
    /// home, work, or a label of your own.
    label: Option<String>,
}

// ---- reading ----------------------------------------------------------------

/// A text of the card as a result shows it.
fn shown(text: &str) -> String {
    cut(strip_invisible(text).trim(), TEXT_CHARS)
}

/// The text of the first line of this name.
fn text(card: &Card, name: &str) -> String {
    card.first(name).map(|(_, p)| p.text()).unwrap_or_default()
}

/// A part of a name or an address as text. Its values, where it has
/// several, are separated by `by`.
fn part(prop: &Prop, at: usize, by: &str) -> String {
    let parts = prop.parts();
    let values = Prop::new("", parts.get(at).copied().unwrap_or_default().to_string());
    values.list().collect::<Vec<_>>().join(by)
}

/// The five parts of the name.
fn name_parts(card: &Card) -> [String; 5] {
    let name = card.first("N");
    std::array::from_fn(|at| name.map_or(String::new(), |(_, n)| part(n, at, " ")))
}

/// The name written out, from its parts.
fn written_out(parts: &[String; 5]) -> String {
    let parts = WRITTEN.iter().map(|at| parts[*at].trim());
    let parts: Vec<&str> = parts.filter(|p| !p.is_empty()).collect();
    parts.join(" ")
}

/// The organisation of the card and its department: those of the first
/// `ORG`.
fn organization(card: &Card) -> (String, String) {
    let Some((_, org)) = card.first("ORG") else {
        return Default::default();
    };
    let mut parts = org.parts().into_iter().map(unescape);
    let name = parts.next().unwrap_or_default();
    let units: Vec<String> = parts.filter(|u| !u.trim().is_empty()).collect();
    (name, units.join(UNITS))
}

/// Between the units of a department, where it has several.
const UNITS: &str = "; ";

/// What the contact is called: its name, or what stands in for one.
fn display_name(card: &Card) -> String {
    let nickname = card.first("NICKNAME").and_then(|(_, n)| n.list().next());
    let candidates = [
        text(card, "FN"),
        written_out(&name_parts(card)),
        organization(card).0,
        nickname.unwrap_or_default(),
        text(card, "EMAIL"),
    ];
    let mut named = candidates
        .iter()
        .map(|c| shown(c))
        .filter(|c| !c.is_empty());
    named.next().unwrap_or_default()
}

/// The label of an email address, a number or a postal address.
fn label(card: &Card, prop: &Prop) -> String {
    if let Some((_, own)) = card.own_label(prop)
        && !own.trim().is_empty()
    {
        // How Apple's address books write their built-in labels.
        let built_in = own
            .strip_prefix("_$!<")
            .and_then(|l| l.strip_suffix(">!$_"));
        return shown(built_in.unwrap_or(&own));
    }
    let has = |of: &str| prop.types().any(|t| t.eq_ignore_ascii_case(of));
    let words = LABELS.iter().filter(|(_, of, _)| has(of));
    words
        .map(|(word, _, _)| *word)
        .collect::<Vec<_>>()
        .join(" ")
}

/// A list of the card: its field in a result, its lines, and how one is
/// shown, without its label.
struct List {
    field: &'static str,
    property: &'static str,
    show: fn(&Prop) -> Value,
}

const EMAILS: List = List {
    field: "email_addresses",
    property: "EMAIL",
    show: |p| json!({"address": shown(&p.text())}),
};

const PHONES: List = List {
    field: "phones",
    property: "TEL",
    show: |p| {
        let number = p.text();
        json!({"number": shown(number.strip_prefix("tel:").unwrap_or(&number))})
    },
};

const ADDRESSES: List = List {
    field: "addresses",
    property: "ADR",
    show: |p| {
        let field = |at| part(p, at, ", ");
        // A post office box and an extension belong to the street here.
        let street: Vec<String> = (0..3).map(field).filter(|s| !s.trim().is_empty()).collect();
        let fields = [street.join(" "), field(5), field(3), field(4), field(6)];
        let [mut street, postcode, city, region, country] = fields.map(|f| shown(&f));
        if [&street, &postcode, &city, &region, &country]
            .iter()
            .all(|f| f.is_empty())
        {
            street = shown(p.param("LABEL").unwrap_or_default());
        }
        json!({
            "street": street, "postcode": postcode, "city": city, "region": region,
            "country": country,
        })
    },
};

/// The entries of a list: where each is in the card, and how it is shown.
/// One that shows nothing is none: it is not named, and stays.
fn listed(card: &Card, list: &List) -> Vec<(usize, Value)> {
    let all = card.all(list.property);
    let all = all.map(|(at, p)| (at, (list.show)(p)));
    let empty = |v: &Value| v.as_object().is_some_and(|o| o.values().all(|f| f == ""));
    all.filter(|(_, v)| !empty(v)).collect()
}

/// A list as get_contact shows it.
fn show_list(card: &Card, list: &List) -> Vec<Value> {
    let entries = card.all(list.property).collect::<Vec<_>>();
    let label_of = |at: usize| {
        let found = entries.iter().find(|(there, _)| *there == at);
        found.map(|(_, p)| label(card, p)).unwrap_or_default()
    };
    let all = listed(card, list).into_iter().take(LIST_MAX);
    all.map(|(at, mut entry)| {
        entry["label"] = json!(label_of(at));
        entry
    })
    .collect()
}

/// A birthday as `YYYY-MM-DD`, or `--MM-DD` without a year; as much of it
/// as the card has. One that is no date is shown as it is written.
fn show_birthday(text: &str) -> String {
    let date = text.split('T').next().unwrap_or_default().trim();
    let digits: String = date.chars().filter(|c| *c != '-').collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return shown(text);
    }
    match (digits.len(), date.starts_with("--")) {
        (4, true) => format!("--{}-{}", &digits[..2], &digits[2..]),
        (8, false) if digits.starts_with(APPLE_NO_YEAR) => {
            format!("--{}-{}", &digits[4..6], &digits[6..])
        }
        (8, false) => format!("{}-{}-{}", &digits[..4], &digits[4..6], &digits[6..]),
        (6, false) => format!("{}-{}", &digits[..4], &digits[4..]),
        _ => shown(text),
    }
}

/// The text of every note of the card.
fn note(card: &Card) -> String {
    let notes: Vec<String> = card.all("NOTE").map(|(_, n)| n.text()).collect();
    strip_invisible(&notes.join("\n\n")).trim().to_string()
}

/// What the card holds and a result does not show, by the names of its
/// lines.
fn other_fields(card: &Card) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut name_it = |name: &str| {
        let name = shown(&name.to_ascii_lowercase());
        if !name.is_empty() && !out.contains(&name) && out.len() < LIST_MAX {
            out.push(name);
        }
    };
    for name in card.names().filter(|n| *n != "BDAY" && !KNOWN.contains(n)) {
        name_it(name);
    }
    for (name, shown) in [
        ("ORG", 1),
        ("TITLE", 1),
        ("BDAY", 1),
        ("EMAIL", LIST_MAX),
        ("TEL", LIST_MAX),
        ("ADR", LIST_MAX),
        ("URL", LIST_MAX),
    ] {
        if card.all(name).count() > shown {
            name_it(name);
        }
    }
    out
}

fn kind(card: &Card) -> String {
    let kind = text(card, "KIND");
    let kind = if kind.is_empty() {
        text(card, "X-ADDRESSBOOKSERVER-KIND")
    } else {
        kind
    };
    shown(&kind.to_lowercase())
}

/// Whether the card is a group: a list of contacts, and none itself.
pub(super) fn is_group(vcard: &str) -> bool {
    kind(&Card::parse(vcard)) == "group"
}

/// A contact in full, as get_contact returns it, without id and etag.
pub(super) fn contact(vcard: &str) -> Value {
    let card = Card::parse(vcard);
    let (organization, department) = organization(&card);
    let name = name_parts(&card);
    let note = note(&card);
    let nicknames = card.all("NICKNAME").flat_map(|(_, n)| n.list());
    let nicknames: Vec<String> = nicknames.take(LIST_MAX).map(|n| shown(&n)).collect();
    let links = card.all("URL").take(LIST_MAX);
    let mut out = json!({
        "name": display_name(&card),
        "prefix": shown(&name[PREFIX]),
        "given_name": shown(&name[GIVEN]),
        "middle_name": shown(&name[MIDDLE]),
        "surname": shown(&name[SURNAME]),
        "suffix": shown(&name[SUFFIX]),
        "nicknames": nicknames,
        "organization": shown(&organization),
        "department": shown(&department),
        "job_title": shown(&text(&card, "TITLE")),
        "email_addresses": show_list(&card, &EMAILS),
        "phones": show_list(&card, &PHONES),
        "addresses": show_list(&card, &ADDRESSES),
        "birthday": show_birthday(&text(&card, "BDAY")),
        "links": links.map(|(_, l)| shown(&l.text())).collect::<Vec<_>>(),
        "note": cut(&note, NOTE_CHARS),
        "other_fields": other_fields(&card),
    });
    if note.chars().count() > NOTE_CHARS {
        out["note_truncated"] = json!(true);
    }
    let kind = kind(&card);
    if !matches!(kind.as_str(), "" | "individual") {
        out["kind"] = json!(kind);
    }
    out
}

/// The UID of a card.
pub(super) fn uid(vcard: &str) -> Option<String> {
    Some(text(&Card::parse(vcard), "UID")).filter(|uid| !uid.is_empty())
}

// ---- searching --------------------------------------------------------------

/// Addresses and numbers of each kind in one search entry.
const ENTRY_LIST_MAX: usize = 5;

/// The lines a search looks in.
const SEARCHED: [&str; 9] = [
    "FN", "N", "NICKNAME", "ORG", "TITLE", "EMAIL", "TEL", "ADR", "NOTE",
];

/// The lines a search reads.
pub(super) const READ: [&str; 11] = [
    "FN",
    "N",
    "NICKNAME",
    "ORG",
    "TITLE",
    "EMAIL",
    "TEL",
    "ADR",
    "NOTE",
    "KIND",
    "X-ADDRESSBOOKSERVER-KIND",
];

/// `text` as a search compares it: a letter with an accent is the same
/// however it is stored, and so is any kind of space.
fn folded(text: &str) -> String {
    let text: String = strip_invisible(text).nfkc().collect();
    text.to_lowercase()
}

/// A contact as a search finds and lists it.
pub(super) struct Found {
    /// The name in lower case, then the id: the order of the results.
    pub(super) order: (String, String),
    text: String,
    numbers: Vec<String>,
    pub(super) entry: Value,
}

impl Found {
    pub(super) fn of(id: String, vcard: &str) -> Found {
        let card = Card::parse(vcard);
        let searched = SEARCHED.iter().flat_map(|name| card.all(name));
        let searched: Vec<String> = searched.map(|(_, p)| p.text()).collect();
        let list = |list: &List, field: &str| -> Vec<Value> {
            let all = listed(&card, list).into_iter().take(ENTRY_LIST_MAX);
            all.map(|(_, entry)| entry[field].clone()).collect()
        };
        let name = display_name(&card);
        let kind = kind(&card);
        let mut entry = json!({
            "id": id,
            "name": name,
            "organization": shown(&organization(&card).0),
            "job_title": shown(&text(&card, "TITLE")),
            "email_addresses": list(&EMAILS, "address"),
            "phones": list(&PHONES, "number"),
        });
        if kind == "group" {
            entry["kind"] = json!(kind);
        }
        Found {
            order: (folded(&name), id),
            text: folded(&searched.join("\n")),
            numbers: card.all("TEL").map(|(_, p)| digits(&p.text())).collect(),
            entry,
        }
    }

    /// Whether every word of `text` is somewhere in the contact, or `text`
    /// is a phone number of it, however either is written.
    pub(super) fn matches(&self, text: &str) -> bool {
        let text = folded(text);
        text.split_whitespace().all(|word| self.text.contains(word))
            || is_number(&text) && self.numbers.iter().any(|n| same_number(n, &digits(&text)))
    }
}

/// Digits a text needs to be looked for as a phone number.
const NUMBER_DIGITS: usize = 4;

fn is_number(text: &str) -> bool {
    !text.contains(char::is_alphabetic)
        && text.chars().filter(char::is_ascii_digit).count() >= NUMBER_DIGITS
}

/// The digits of a phone number without the zeros before it, which are
/// dialled at home or before a country code and are no part of it.
fn digits(number: &str) -> String {
    let number = number.replace("(0)", "");
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    digits.trim_start_matches('0').to_string()
}

/// Whether `asked` is the number `stored` or a part of it. A number stored
/// without its country code is found by the one with it.
fn same_number(stored: &str, asked: &str) -> bool {
    asked.len() >= NUMBER_DIGITS
        && (stored.contains(asked) || stored.len() >= 7 && asked.ends_with(stored))
}

// ---- writing ----------------------------------------------------------------

/// Checks a field of one line.
fn check_line(field: &str, text: &str) -> Result<(), ToolError> {
    if text.chars().count() > TEXT_CHARS || unprintable(text) {
        return Err(ToolError::invalid(format!(
            "{field} has at most {TEXT_CHARS} characters and no control characters, line \
             breaks or invisible characters"
        )));
    }
    Ok(())
}

/// Checks a text that may have several lines.
fn check_lines(field: &str, text: &str, max: usize) -> Result<(), ToolError> {
    let control = |c: char| c.is_control() && c != '\n' && c != '\t';
    if text.chars().count() > max || text.chars().any(control) || has_invisible(text) {
        return Err(ToolError::invalid(format!(
            "{field} has at most {max} characters, no control characters but line feeds and \
             tabs, and no invisible characters"
        )));
    }
    Ok(())
}

fn check_count(field: &str, count: usize) -> Result<(), ToolError> {
    if count > LIST_MAX {
        return Err(ToolError::invalid(format!(
            "{field} holds at most {LIST_MAX} entries"
        )));
    }
    Ok(())
}

/// `text` without white space around it.
fn trimmed(text: &Option<String>) -> &str {
    text.as_deref().unwrap_or_default().trim()
}

/// What a field is to become, if it was given and is not so already.
fn wanted<'a>(field: &'a Option<String>, now: &str) -> Option<&'a str> {
    let text = field.as_deref()?.trim();
    (text != shown(now)).then_some(text)
}

/// An entry of a list as the caller gave it.
struct Given {
    /// As a result would show it, without its label.
    shown: Value,
    label: Option<String>,
    /// The line it is stored as when it is new, or why it is not.
    new: Result<Prop, ToolError>,
}

fn given_email(e: &Email) -> Given {
    let address = e.address.trim();
    let usable = is_address(address) && address.chars().count() <= TEXT_CHARS;
    let new = if usable {
        Ok(Prop::new("EMAIL", escape(address)))
    } else {
        Err(ToolError::invalid(format!(
            "email_addresses: an address needs exactly one @, no white space, and at most \
             {TEXT_CHARS} characters"
        )))
    };
    Given {
        shown: json!({"address": address}),
        label: e.label.clone(),
        new,
    }
}

fn given_phone(p: &Phone) -> Given {
    let number = p.number.trim();
    let new = check_line("phones: a number", number).and_then(|()| {
        if !number.contains(|c: char| c.is_ascii_digit()) {
            return Err(ToolError::invalid("phones: a number needs a digit"));
        }
        Ok(Prop::new("TEL", escape(number)))
    });
    Given {
        shown: json!({"number": number}),
        label: p.label.clone(),
        new,
    }
}

fn given_address(a: &Address) -> Given {
    let street = trimmed(&a.street);
    let [postcode, city, region, country] =
        [&a.postcode, &a.city, &a.region, &a.country].map(trimmed);
    let check = || {
        check_lines("addresses: a street", street, TEXT_CHARS)?;
        check_line("addresses: a postcode", postcode)?;
        check_line("addresses: a city", city)?;
        check_line("addresses: a region", region)?;
        check_line("addresses: a country", country)?;
        if [street, postcode, city, region, country]
            .iter()
            .all(|f| f.is_empty())
        {
            return Err(ToolError::invalid("addresses: an address needs a field"));
        }
        let parts = ["", "", street, city, region, postcode, country].map(escape);
        Ok(Prop::new("ADR", parts.join(";")))
    };
    Given {
        shown: json!({
            "street": street, "postcode": postcode, "city": city, "region": region,
            "country": country,
        }),
        label: a.label.clone(),
        new: check(),
    }
}

/// Gives a line, the one at `at` or a new one, another label. What else it
/// says about itself stays.
fn set_label(
    card: &mut Card,
    at: Option<usize>,
    prop: &mut Prop,
    label: &str,
    list: &List,
) -> Result<(), ToolError> {
    check_line(&format!("{}: a label", list.field), label)?;
    let is_phone = list.property == "TEL";
    let known: Option<Vec<&str>> = label
        .split_whitespace()
        .map(|word| {
            let same = |l: &&(&str, &str, bool)| l.0.eq_ignore_ascii_case(word);
            let found = LABELS.iter().find(same).filter(|l| is_phone || !l.2);
            found.map(|l| l.1)
        })
        .collect();
    let own = known.is_none().then_some(label);
    prop.change_types(&LABEL_TYPES, &known.unwrap_or_default());
    card.set_own_label(at, prop, own);
    Ok(())
}

/// Makes a list the one given. An entry that is there already stays, with
/// everything the tools do not show of it.
fn edit_list(card: &mut Card, list: &List, given: Vec<Given>) -> Result<(), ToolError> {
    check_count(list.field, given.len())?;
    let mut stored = Vec::new();
    for (at, shown) in listed(card, list) {
        if let Some((_, prop)) = card.all(list.property).find(|(there, _)| *there == at) {
            stored.push((at, shown, label(card, prop), prop.clone()));
        }
    }
    if stored.len() > LIST_MAX {
        return Err(ToolError::refused(
            "too_many_entries",
            format!(
                "this contact has more than {LIST_MAX} {}, so not all of them are shown; change \
                 them in an address book",
                list.field
            ),
        ));
    }
    // Each entry is taken once, by the one given that is the same in all it
    // says: where a number is stored twice, neither gets the other's label.
    let mut same: Vec<Option<(usize, String, Prop)>> = given.iter().map(|_| None).collect();
    for with_label in [true, false] {
        for (g, same) in given.iter().zip(&mut same).filter(|(_, s)| s.is_none()) {
            let wanted = g.label.as_deref().map(str::trim);
            let found = stored.iter().position(|(_, shown, label, _)| {
                *shown == g.shown && (!with_label || wanted == Some(label))
            });
            if let Some(i) = found {
                let (at, _, label, prop) = stored.remove(i);
                *same = Some((at, label, prop));
            }
        }
    }
    for (g, same) in given.into_iter().zip(same) {
        let wanted = g.label.as_deref().map(str::trim);
        match same {
            Some((at, label, mut prop)) => {
                if let Some(wanted) = wanted.filter(|w| *w != label) {
                    set_label(card, Some(at), &mut prop, wanted, list)?;
                    card.set(at, prop);
                }
            }
            None => {
                let mut prop = g.new?;
                if let Some(wanted) = wanted.filter(|w| !w.is_empty()) {
                    set_label(card, None, &mut prop, wanted, list)?;
                }
                card.put(None, prop);
            }
        }
    }
    stored.iter().for_each(|(at, ..)| card.remove(*at));
    Ok(())
}

/// Where `word` stands in `text` as a word of its own, if it does so once.
fn only_word(text: &str, word: &str) -> Option<std::ops::Range<usize>> {
    let ends = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    let mut found = text.match_indices(word).filter(|(at, _)| {
        ends(text[..*at].chars().next_back()) && ends(text[at + word.len()..].chars().next())
    });
    match (found.next(), found.next()) {
        (Some((at, _)), None) if !word.is_empty() => Some(at..at + word.len()),
        _ => None,
    }
}

/// A full name of the user's own ("Lovelace, Ada") with the parts of the
/// name that change replaced where they stand. One that does not hold them
/// stays as it is.
fn follow(full: &str, old: &[String; 5], new: &[String; 5]) -> String {
    let mut edits: Vec<_> = [GIVEN, SURNAME]
        .iter()
        .filter(|at| old[**at] != new[**at])
        .filter_map(|at| Some((only_word(full, &old[*at])?, new[*at].as_str())))
        .collect();
    edits.sort_by_key(|(place, _)| std::cmp::Reverse(place.start));
    if edits.windows(2).any(|w| w[1].0.end > w[0].0.start) {
        return full.to_string();
    }
    let mut out = full.to_string();
    let removes = edits.iter().any(|(_, new)| new.is_empty());
    for (place, new) in edits {
        out.replace_range(place, new);
    }
    if removes {
        let words: Vec<&str> = out.split_whitespace().collect();
        out = words.join(" ").trim_matches([' ', ',']).to_string();
    }
    out
}

/// Changes the parts of the name, and the name written out with them. A
/// contact without a name of its own is called by its organisation.
fn edit_name(card: &mut Card, fields: &Fields) -> Result<(), ToolError> {
    let old = name_parts(card);
    let mut new = old.clone();
    for (at, field) in [(GIVEN, &fields.given_name), (SURNAME, &fields.surname)] {
        if let Some(text) = wanted(field, &old[at]) {
            new[at] = text.to_string();
        }
    }
    let old_organization = organization(card).0.trim().to_string();
    let organization = wanted(&fields.organization, &old_organization);
    let renamed = new != old;
    if !renamed && organization.is_none() {
        return Ok(());
    }
    let organization = organization.unwrap_or(&old_organization);

    let full = card.first("FN").map(|(at, p)| (at, p.clone()));
    let old_full = full.as_ref().map(|(_, p)| p.text().trim().to_string());
    let old_full = old_full.unwrap_or_default();
    let had_parts = !written_out(&old).is_empty();
    let first_of = |a: &str, b: &str| {
        if a.is_empty() {
            b.to_string()
        } else {
            a.to_string()
        }
    };
    let by_name = written_out(&new);
    let called_by_organization = !old_full.is_empty() && old_full == old_organization;
    let new_full = if old_full == written_out(&old) || called_by_organization && !had_parts {
        first_of(&by_name, organization)
    } else if called_by_organization {
        // A company that also has the name of a person.
        first_of(organization, &by_name)
    } else if !renamed {
        old_full.clone()
    } else if had_parts {
        follow(&old_full, &old, &new)
    } else if fields.given_name.is_some() && fields.surname.is_some() {
        by_name
    } else {
        return Err(ToolError::invalid(
            "this contact has a name that is not split up: give given_name and surname together",
        ));
    };
    if new_full.is_empty() {
        return Err(ToolError::invalid(
            "a contact needs a given_name, a surname or an organization",
        ));
    }

    if renamed {
        let stored = card.first("N").map(|(at, p)| (at, p.clone()));
        let (at, mut prop) = stored.map_or_else(
            || (None, Prop::new("N", String::new())),
            |(at, p)| (Some(at), p),
        );
        let mut parts: Vec<String> = prop.parts().into_iter().map(str::to_string).collect();
        parts.resize(parts.len().max(5), String::new());
        for part in [GIVEN, SURNAME].into_iter().filter(|p| old[*p] != new[*p]) {
            parts[part] = escape(&new[part]);
        }
        prop.value = parts.join(";");
        // It sorts by the name it had, and is put together as that was.
        prop.remove_param("SORT-AS");
        prop.remove_param("JSCOMPS");
        card.put(at, prop);
    }
    if new_full != old_full {
        let (at, mut prop) = full.map_or_else(
            || (None, Prop::new("FN", String::new())),
            |(at, p)| (Some(at), p),
        );
        prop.value = escape(&new_full);
        card.put(at, prop);
    }
    Ok(())
}

fn edit_organization(card: &mut Card, fields: &Fields) {
    let (name, department) = organization(card);
    let new_name = wanted(&fields.organization, &name);
    let new_department = wanted(&fields.department, &department);
    if new_name.is_none() && new_department.is_none() {
        return;
    }
    let stored = card.first("ORG").map(|(at, p)| (at, p.clone()));
    let (at, mut prop) = stored.map_or_else(
        || (None, Prop::new("ORG", String::new())),
        |(at, p)| (Some(at), p),
    );
    let mut parts: Vec<String> = prop.parts().into_iter().map(str::to_string).collect();
    if let Some(name) = new_name {
        parts[0] = escape(name);
    }
    if let Some(new) = new_department {
        // Units that were shown as one text are given as one.
        let several = parts[1..].iter().filter(|u| !u.trim().is_empty()).count() > 1;
        parts.truncate(1);
        if several {
            parts.extend(new.split(UNITS).map(escape));
        } else if !new.is_empty() {
            parts.push(escape(new));
        }
    }
    prop.value = parts.join(";");
    edit(card, at, prop, parts.iter().all(|p| p.trim().is_empty()));
}

/// Puts a line in its place, or removes the one there when it is empty.
fn edit(card: &mut Card, at: Option<usize>, prop: Prop, empty: bool) {
    match at {
        Some(at) if empty => card.remove(at),
        None if empty => {}
        at => card.put(at, prop),
    }
}

fn edit_job_title(card: &mut Card, fields: &Fields) {
    let Some(title) = wanted(&fields.job_title, &text(card, "TITLE")) else {
        return;
    };
    let stored = card.first("TITLE").map(|(at, p)| (at, p.clone()));
    let (at, mut prop) = stored.map_or_else(
        || (None, Prop::new("TITLE", String::new())),
        |(at, p)| (Some(at), p),
    );
    prop.value = escape(title);
    edit(card, at, prop, title.is_empty());
}

/// Reads `YYYY-MM-DD`, or `--MM-DD` for a birthday without a year, as it is
/// stored: (the date, whether it has a year).
fn parse_birthday(text: &str) -> Result<(String, bool), ToolError> {
    use chrono::Datelike;
    // Apple's year is a leap year: the 29th of February is a day too.
    let (date, has_year) = match text.strip_prefix("--") {
        Some(day) => (format!("{APPLE_NO_YEAR}-{day}"), false),
        None => (text.to_string(), true),
    };
    let day = Some(&date)
        .filter(|d| d.len() == 10 && d.starts_with(|c: char| c.is_ascii_digit()))
        .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
        .filter(|d| !has_year || d.year() > 1604)
        .ok_or_else(|| {
            ToolError::invalid("birthday is a date, YYYY-MM-DD, or --MM-DD without the year")
        })?;
    Ok((day.format("%Y%m%d").to_string(), has_year))
}

fn edit_birthday(card: &mut Card, fields: &Fields) -> Result<(), ToolError> {
    let stored = card.first("BDAY").map(|(at, p)| (at, p.clone()));
    let now = stored.as_ref().map(|(_, p)| show_birthday(&p.text()));
    let Some(birthday) = wanted(&fields.birthday, &now.unwrap_or_default()) else {
        return Ok(());
    };
    let (at, mut prop) = stored.map_or_else(
        || (None, Prop::new("BDAY", String::new())),
        |(at, p)| (Some(at), p),
    );
    if !birthday.is_empty() {
        let (date, has_year) = parse_birthday(birthday)?;
        for param in ["VALUE", "CALSCALE", APPLE_OMIT_YEAR] {
            prop.remove_param(param);
        }
        if !has_year {
            prop.add_param(APPLE_OMIT_YEAR, APPLE_NO_YEAR);
        }
        prop.add_param("VALUE", "DATE");
        prop.value = date;
    }
    edit(card, at, prop, birthday.is_empty());
    Ok(())
}

fn edit_note(card: &mut Card, fields: &Fields) -> Result<(), ToolError> {
    let Some(text) = fields.note.as_deref().map(str::trim) else {
        return Ok(());
    };
    let now = note(card);
    if text == now || text == cut(&now, NOTE_CHARS) {
        return Ok(());
    }
    if now.chars().count() > NOTE_CHARS && !text.is_empty() {
        return Err(ToolError::refused(
            "note_too_long",
            format!(
                "only the first {NOTE_CHARS} characters of this note are shown, and a new one \
                 would remove the rest; change it in an address book"
            ),
        ));
    }
    check_lines("note", text, NOTE_CHARS)?;
    let mut stored: Vec<(usize, Prop)> = card.all("NOTE").map(|(at, p)| (at, p.clone())).collect();
    stored
        .drain(1.min(stored.len())..)
        .for_each(|(at, _)| card.remove(at));
    let (at, mut prop) = stored.pop().map_or_else(
        || (None, Prop::new("NOTE", String::new())),
        |(at, p)| (Some(at), p),
    );
    prop.value = escape(text);
    edit(card, at, prop, text.is_empty());
    Ok(())
}

/// The vCard with `fields` as given, checked against the rules for what is
/// written; none when it is so already.
pub(super) fn changed(
    vcard: &str,
    fields: &Fields,
    now: DateTime<Utc>,
) -> Result<Option<String>, ToolError> {
    let mut card = Card::parse(vcard);
    let name = name_parts(&card);
    let (organization, department) = organization(&card);
    for (field, text, now) in [
        ("given_name", &fields.given_name, &name[GIVEN]),
        ("surname", &fields.surname, &name[SURNAME]),
        ("organization", &fields.organization, &organization),
        ("department", &fields.department, &department),
        ("job_title", &fields.job_title, &text(&card, "TITLE")),
    ] {
        check_line(field, wanted(text, now).unwrap_or_default())?;
    }
    edit_name(&mut card, fields)?;
    edit_organization(&mut card, fields);
    edit_job_title(&mut card, fields);
    if let Some(emails) = &fields.emails {
        edit_list(&mut card, &EMAILS, emails.iter().map(given_email).collect())?;
    }
    if let Some(phones) = &fields.phones {
        edit_list(&mut card, &PHONES, phones.iter().map(given_phone).collect())?;
    }
    if let Some(addresses) = &fields.addresses {
        edit_list(
            &mut card,
            &ADDRESSES,
            addresses.iter().map(given_address).collect(),
        )?;
    }
    edit_birthday(&mut card, fields)?;
    edit_note(&mut card, fields)?;
    if !card.changed() {
        return Ok(None);
    }
    if let Some((at, mut rev)) = card.first("REV").map(|(at, p)| (at, p.clone())) {
        rev.value = now.format("%Y%m%dT%H%M%SZ").to_string();
        card.set(at, rev);
    }
    card.finish(vcard).map(Some)
}

/// The vCard of a new contact.
pub(super) fn new(fields: &Fields, uid: &str, now: DateTime<Utc>) -> Result<String, ToolError> {
    let empty = format!(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nPRODID:-//stalwart-mcp//EN\r\nUID:{uid}\r\nREV:\r\nEND:VCARD\r\n"
    );
    let named = |vcard: &String| Card::parse(vcard).first("FN").is_some();
    changed(&empty, fields, now)?.filter(named).ok_or_else(|| {
        ToolError::invalid("a contact needs a given_name, a surname or an organization")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A contact as an iPhone writes it, as Stalwart returns it.
    const STORED: &str = "BEGIN:VCARD\r\nVERSION:4.0\r\nPRODID:-//Apple Inc.//iPhone OS 26.0//EN\r\nUID:u\r\nN:Lovelace;Ada;King;Dr.;MP\r\nFN:Dr. Ada King Lovelace MP\r\nNICKNAME:Countess\r\nitem1.ORG:Engines Ltd;Analysis\r\nitem1.X-ABLabel:Old job\r\nTITLE:Programmer\r\nROLE:Author\r\nEMAIL;TYPE=INTERNET,HOME,pref:ada@example.org\r\nitem2.EMAIL;TYPE=INTERNET:ada@engines.example\r\nitem2.X-ABLabel:_$!<Other>!$_\r\nTEL;TYPE=IPHONE,CELL,VOICE,pref:0170 1234567\r\nitem3.TEL:+49 30 555\r\nitem3.X-ABLabel:Boat\r\nitem4.ADR;TYPE=HOME:;;Elm Street 5\\nBack door;London;;N1;UK\r\nitem4.X-ABADR:gb\r\nBDAY;VALUE=DATE:18151210\r\nitem5.X-ABDATE:18350708\r\nitem5.X-ABLabel:_$!<Anniversary>!$_\r\nNOTE:Likes looms\\nand numbers\\, both\r\nURL;TYPE=WORK:https://engines.example\r\nX-SOCIALPROFILE;TYPE=twitter:https://x.example/ada\r\nPHOTO;TYPE=JPEG:data:image/jpeg;base64\\,/9j/4AAQSkZJRg==\r\nREV:20260102T030405Z\r\nEND:VCARD\r\n";

    fn now() -> DateTime<Utc> {
        "2026-12-28T17:00:00Z".parse().unwrap()
    }

    /// A card with these lines and a name.
    fn card(lines: &[&str]) -> String {
        format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:u\r\n{}\r\nEND:VCARD\r\n",
            lines.join("\r\n")
        )
    }

    fn email(address: &str, label: Option<&str>) -> Email {
        Email {
            address: address.into(),
            label: label.map(Into::into),
        }
    }

    fn phone(number: &str, label: Option<&str>) -> Phone {
        Phone {
            number: number.into(),
            label: label.map(Into::into),
        }
    }

    fn some(text: &str) -> Option<String> {
        Some(text.into())
    }

    fn edited(vcard: &str, fields: Fields) -> String {
        let new = changed(vcard, &fields, now()).unwrap();
        new.unwrap_or_else(|| vcard.to_string())
    }

    /// The lines an edit takes away and the ones it adds, but for `REV`.
    fn diff(vcard: &str, fields: Fields) -> (Vec<String>, Vec<String>) {
        let after = edited(vcard, fields);
        let lines = |text: &str| -> Vec<String> {
            let text = text.replace("\r\n ", "");
            let lines = text.split("\r\n").filter(|l| !l.starts_with("REV"));
            lines.map(str::to_string).collect()
        };
        let (mut gone, mut new) = (lines(vcard), lines(&after));
        gone.retain(|line| match new.iter().position(|n| n == line) {
            Some(at) => {
                new.remove(at);
                false
            }
            None => true,
        });
        (gone, new)
    }

    #[track_caller]
    fn changes(vcard: &str, fields: Fields, gone: &[&str], new: &[&str]) {
        let (g, n) = diff(vcard, fields);
        assert_eq!((g, n), (strings(gone), strings(new)));
    }

    fn strings(of: &[&str]) -> Vec<String> {
        of.iter().map(|s| s.to_string()).collect()
    }

    #[track_caller]
    fn invalid(vcard: &str, fields: Fields) -> String {
        match changed(vcard, &fields, now()) {
            Err(ToolError::InvalidArgument(m)) => m,
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    fn refused(vcard: &str, fields: Fields, expected: &str) {
        match changed(vcard, &fields, now()) {
            Err(ToolError::Refused { reason, .. }) => assert_eq!(reason, expected),
            other => panic!("{other:?}"),
        }
    }

    /// Everything `contact` shows, given back.
    fn as_read(vcard: &str) -> Fields {
        let shown = contact(vcard);
        let text = |field: &str| shown[field].as_str().map(str::to_string);
        let mut lists = shown.clone();
        crate::tools::absent_means_unset(&mut lists);
        let list = |field: &str| lists.get(field).cloned().unwrap_or(json!([]));
        Fields {
            given_name: text("given_name"),
            surname: text("surname"),
            organization: text("organization"),
            department: text("department"),
            job_title: text("job_title"),
            emails: serde_json::from_value(list("email_addresses")).unwrap(),
            phones: serde_json::from_value(list("phones")).unwrap(),
            addresses: serde_json::from_value(list("addresses")).unwrap(),
            birthday: text("birthday"),
            note: text("note"),
        }
    }

    #[test]
    fn a_contact_is_shown_in_full() {
        let out = contact(STORED);
        // A field named as the list of a list tool would be taken for it.
        for list in crate::usage::LISTS {
            assert!(out.get(list).is_none(), "{list}");
        }
        assert_eq!(
            out,
            json!({
                "name": "Dr. Ada King Lovelace MP",
                "prefix": "Dr.",
                "given_name": "Ada",
                "middle_name": "King",
                "surname": "Lovelace",
                "suffix": "MP",
                "nicknames": ["Countess"],
                "organization": "Engines Ltd",
                "department": "Analysis",
                "job_title": "Programmer",
                "email_addresses": [
                    {"address": "ada@example.org", "label": "home"},
                    {"address": "ada@engines.example", "label": "Other"}
                ],
                "phones": [
                    {"number": "0170 1234567", "label": "mobile"},
                    {"number": "+49 30 555", "label": "Boat"}
                ],
                "addresses": [{
                    "street": "Elm Street 5\nBack door", "postcode": "N1", "city": "London",
                    "region": "", "country": "UK", "label": "home"
                }],
                "birthday": "1815-12-10",
                "links": ["https://engines.example"],
                "note": "Likes looms\nand numbers, both",
                "other_fields": ["role", "x-abdate", "x-socialprofile", "photo"],
            })
        );
    }

    #[test]
    fn a_contact_written_by_other_apps_is_read() {
        let out = contact(&card(&[
            "N;SORT-AS=\"Swan,Eve\":Swan;Eve,Maria;;;",
            "TEL;TYPE=VOICE,HOME;PREF=1;VALUE=URI:tel:+49-30-2;ext=5",
            "ADR;LABEL=\"Lane 1^nBonn\";TYPE=HOME:;;;;;;",
            "ADR:Box 7;;Lane 1;Bonn;;53111;",
            "ADR:;;;;;;",
            r"ORG:A\;B;C;D",
            "ORG:Second",
            "KIND:org",
        ]));
        assert_eq!(out["name"], "Eve Maria Swan");
        assert_eq!(out["given_name"], "Eve Maria");
        assert_eq!(
            out["phones"],
            json!([{"number": "+49-30-2;ext=5", "label": "home"}])
        );
        let streets: Vec<&Value> = out["addresses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| &a["street"])
            .collect();
        assert_eq!(streets, ["Lane 1\nBonn", "Box 7 Lane 1"]);
        assert_eq!(
            (&out["organization"], &out["department"]),
            (&json!("A;B"), &json!("C; D"))
        );
        assert_eq!(
            (&out["kind"], &out["other_fields"]),
            (&json!("org"), &json!(["org"]))
        );
    }

    #[test]
    fn birthdays_are_shown_as_far_as_they_are_known() {
        for (stored, expected) in [
            ("19800203", "1980-02-03"),
            ("1980-02-03", "1980-02-03"),
            ("--0203", "--02-03"),
            ("--02-03", "--02-03"),
            // Apple's year for "no year".
            ("16040229", "--02-29"),
            ("1980", "1980"),
            ("1980-02", "1980-02"),
            ("19800203T000000Z", "1980-02-03"),
            // No date: as it is written.
            ("circa 1800", "circa 1800"),
            ("Tuesday", "Tuesday"),
            ("---03", "---03"),
            ("", ""),
        ] {
            assert_eq!(show_birthday(stored), expected, "{stored}");
        }
    }

    /// Text no reader sees is not passed on, and what is written holds
    /// none and no line break where there is one line.
    #[test]
    fn invisible_text_is_neither_shown_nor_written() {
        let out = contact(&card(&["FN:Ada\u{200B}\u{E0041}", "NOTE:a\u{202E}b\\nc"]));
        assert_eq!(
            (&out["name"], &out["note"]),
            (&json!("Ada"), &json!("ab\nc"))
        );
        let long = "x".repeat(151);
        for bad in [
            "a\nb",
            "a\rb",
            "a\u{200B}",
            "\u{202E}a",
            "a\u{2028}b",
            &long,
        ] {
            for fields in [
                Fields {
                    given_name: some(bad),
                    ..Default::default()
                },
                Fields {
                    surname: some(bad),
                    ..Default::default()
                },
                Fields {
                    organization: some(bad),
                    ..Default::default()
                },
                Fields {
                    department: some(bad),
                    ..Default::default()
                },
                Fields {
                    job_title: some(bad),
                    ..Default::default()
                },
                Fields {
                    emails: Some(vec![email("a@example.com", Some(bad))]),
                    ..Default::default()
                },
                Fields {
                    // Also as the label of an entry that is there.
                    emails: Some(vec![email("ada@example.org", Some(bad))]),
                    ..Default::default()
                },
                Fields {
                    phones: Some(vec![phone("1", Some(bad))]),
                    ..Default::default()
                },
                Fields {
                    phones: Some(vec![phone(&format!("1{bad}"), None)]),
                    ..Default::default()
                },
            ] {
                invalid(STORED, fields);
            }
        }
        for bad in ["a\rb", "a\u{200B}", &"x".repeat(NOTE_CHARS + 1)] {
            invalid(
                STORED,
                Fields {
                    note: some(bad),
                    ..Default::default()
                },
            );
        }
    }

    /// The error names the rule and never what was given.
    #[test]
    fn unusable_values_are_refused_without_repeating_them() {
        let birthday = |text: &str| Fields {
            birthday: some(text),
            ..Default::default()
        };
        let emails = |emails| Fields {
            emails: Some(emails),
            ..Default::default()
        };
        for fields in [
            emails(vec![email("kestrel", None)]),
            emails(vec![email("kestrel @x", None)]),
            emails((0..21).map(|i| email(&format!("k{i}@x"), None)).collect()),
            Fields {
                phones: Some(vec![phone("kestrel", None)]),
                ..Default::default()
            },
            Fields {
                addresses: Some(vec![Address {
                    street: some(" "),
                    postcode: None,
                    city: None,
                    region: None,
                    country: None,
                    label: some("kestrel"),
                }]),
                ..Default::default()
            },
            birthday("kestrel"),
            birthday("1980-02-30"),
            birthday("1980-2-3"),
            birthday("-999-01-01"),
            birthday("+980-01-01"),
            // Would read back as a day without a year.
            birthday("1604-01-01"),
        ] {
            let message = invalid(STORED, fields);
            assert!(!message.contains("kestrel"), "{message}");
        }
    }

    /// What was read can be given back and is no change, whatever another
    /// app stored: text no tool would write among it.
    #[test]
    fn what_was_read_is_no_change() {
        let long = "x".repeat(400);
        let odd = card(&[
            &format!("N:{long};G,H;;;"),
            &format!("FN:{long}"),
            &format!("ORG:{long};A;B"),
            &format!("item1.EMAIL:no address {long}"),
            &format!("item1.X-ABLabel:{long}"),
            "EMAIL:",
            "TEL:ask reception",
            "TEL:1\u{200B}23",
            "ADR;TYPE=HOME:;;;;;;",
            "ADR:Box;2nd;Lane 1;;;;",
            "BDAY;VALUE=TEXT:circa 1800",
            &format!("NOTE:{}", "y".repeat(NOTE_CHARS + 5)),
        ]);
        for stored in [STORED, &odd, &card(&["TEL:5"])] {
            let none = changed(stored, &as_read(stored), now());
            assert_eq!(none, Ok(None), "{}", contact(stored));
            assert_eq!(changed(stored, &Fields::default(), now()), Ok(None));
        }
    }

    /// A change of one field leaves every line of the others as it is, the
    /// labels, the photo and what the tools do not know among them.
    #[test]
    fn a_field_changes_its_own_line() {
        let set = |f: fn(&mut Fields)| {
            let mut fields = Fields::default();
            f(&mut fields);
            fields
        };
        for (fields, gone, new) in [
            (
                set(|f| f.note = some("Short; and, sweet")),
                &["NOTE:Likes looms\\nand numbers\\, both"][..],
                &[r"NOTE:Short\; and\, sweet"][..],
            ),
            (
                set(|f| f.organization = some("Looms Ltd")),
                &["item1.ORG:Engines Ltd;Analysis"],
                &["item1.ORG:Looms Ltd;Analysis"],
            ),
            (
                set(|f| f.department = some("")),
                &["item1.ORG:Engines Ltd;Analysis"],
                &["item1.ORG:Engines Ltd"],
            ),
            (
                set(|f| {
                    f.organization = some("");
                    f.department = some("");
                }),
                &["item1.ORG:Engines Ltd;Analysis", "item1.X-ABLabel:Old job"],
                &[],
            ),
            // A role is no job title.
            (
                set(|f| f.job_title = some("Countess")),
                &["TITLE:Programmer"],
                &["TITLE:Countess"],
            ),
            (set(|f| f.job_title = some("")), &["TITLE:Programmer"], &[]),
            (
                set(|f| f.birthday = some("--12-10")),
                &["BDAY;VALUE=DATE:18151210"],
                &["BDAY;X-APPLE-OMIT-YEAR=1604;VALUE=DATE:16041210"],
            ),
            (
                set(|f| f.birthday = some("")),
                &["BDAY;VALUE=DATE:18151210"],
                &[],
            ),
        ] {
            changes(STORED, fields, gone, new);
        }
        assert!(edited(STORED, set(|f| f.note = some("x"))).contains("REV:20261228T170000Z\r\n"));
        // A birthday that gets its year, and one that was text.
        for stored in [
            "BDAY;X-APPLE-OMIT-YEAR=1604;VALUE=DATE:16040203",
            "BDAY;VALUE=TEXT:once",
        ] {
            let year = set(|f| f.birthday = some("1980-02-03"));
            changes(
                &card(&["FN:A", stored]),
                year,
                &[stored],
                &["BDAY;VALUE=DATE:19800203"],
            );
        }
        // Units shown as one text stay several.
        let units = set(|f| f.department = some("B; D"));
        changes(
            &card(&["FN:A", "ORG:O;B;C"]),
            units,
            &["ORG:O;B;C"],
            &["ORG:O;B;D"],
        );
    }

    /// Of a list only the entries that change are touched, and one that
    /// stays keeps what the tools do not show.
    #[test]
    fn a_list_changes_by_its_entries() {
        let fields = Fields {
            emails: Some(vec![
                email("new@example.org", Some("work")),
                email("ada@example.org", None),
            ]),
            phones: Some(vec![
                phone("0170 1234567", Some("work mobile")),
                phone("+49 30 555", Some("Yacht")),
                phone("+1 2", Some("Hut, old")),
            ]),
            ..Default::default()
        };
        changes(
            STORED,
            fields,
            &[
                "item2.EMAIL;TYPE=INTERNET:ada@engines.example",
                "item2.X-ABLabel:_$!<Other>!$_",
                "TEL;TYPE=IPHONE,CELL,VOICE,pref:0170 1234567",
                "item3.X-ABLabel:Boat",
            ],
            &[
                "TEL;TYPE=VOICE,pref,WORK,CELL:0170 1234567",
                "item3.X-ABLabel:Yacht",
                "EMAIL;TYPE=WORK:new@example.org",
                "item6.X-ABLabel:Hut\\, old",
                "item6.TEL:+1 2",
            ],
        );
        let addresses = |addresses| Fields {
            addresses: Some(addresses),
            ..Default::default()
        };
        let gone = [
            "item4.ADR;TYPE=HOME:;;Elm Street 5\\nBack door;London;;N1;UK",
            "item4.X-ABADR:gb",
        ];
        changes(STORED, addresses(vec![]), &gone, &[]);
        let new = Address {
            street: some("Elm Street 6\nBack; door"),
            postcode: some("N1"),
            city: some("London"),
            region: None,
            country: some("UK"),
            label: some("home"),
        };
        let line = r"ADR;TYPE=HOME:;;Elm Street 6\nBack\; door;London;;N1;UK";
        changes(STORED, addresses(vec![new]), &gone, &[line]);
    }

    /// A number with a label of the user's own that gets another one stays
    /// (over JMAP, Stalwart 1.3 deleted it).
    #[test]
    fn another_label_never_costs_the_number() {
        for (label, gone, new) in [
            (
                "work",
                &["item3.TEL:+49 30 555", "item3.X-ABLabel:Boat"][..],
                &["item3.TEL;TYPE=WORK:+49 30 555"][..],
            ),
            ("", &["item3.X-ABLabel:Boat"], &[]),
            ("Hut", &["item3.X-ABLabel:Boat"], &["item3.X-ABLabel:Hut"]),
        ] {
            let phones = vec![
                phone("0170 1234567", None),
                phone("+49 30 555", Some(label)),
            ];
            let fields = Fields {
                phones: Some(phones),
                ..Default::default()
            };
            changes(STORED, fields, gone, new);
        }
    }

    /// Where a number is stored twice, each keeps its own label.
    #[test]
    fn entries_that_are_the_same_in_all_are_matched_first() {
        let stored = card(&["FN:A", "TEL;TYPE=WORK:1", "TEL;TYPE=HOME:1"]);
        let phones = |phones| Fields {
            phones: Some(phones),
            ..Default::default()
        };
        for list in [
            vec![phone("1", Some("home")), phone("1", Some("work"))],
            vec![phone("1", None), phone("1", Some("work"))],
            vec![phone("1", None), phone("1", None)],
        ] {
            changes(&stored, phones(list), &[], &[]);
        }
        let one = vec![phone("1", Some("home"))];
        changes(&stored, phones(one), &["TEL;TYPE=WORK:1"], &[]);
    }

    /// A list or a note that is not shown in full is not replaced by what
    /// was shown of it. A note can still be removed.
    #[test]
    fn what_is_too_long_to_show_is_not_replaced() {
        let many: Vec<String> = (0..21).map(|i| format!("EMAIL:a{i}@example.org")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let stored = card(&many);
        assert_eq!(contact(&stored)["other_fields"], json!(["email"]));
        let none = Fields {
            emails: Some(vec![]),
            ..Default::default()
        };
        refused(&stored, none, "too_many_entries");

        let line = format!("NOTE:{}", "y".repeat(NOTE_CHARS + 1));
        let stored = card(&["FN:A", &line]);
        let shown = contact(&stored);
        assert_eq!(shown["note_truncated"], true);
        let note = |text: &str| Fields {
            note: some(text),
            ..Default::default()
        };
        let more = format!("{} and more", shown["note"].as_str().unwrap());
        refused(&stored, note(&more), "note_too_long");
        refused(&stored, note("other"), "note_too_long");
        changes(&stored, note(""), &[&line], &[]);
        // Several notes are shown as one, and replaced as one.
        let stored = card(&["FN:A", "NOTE:a", "NOTE:b"]);
        assert_eq!(contact(&stored)["note"], "a\n\nb");
        changes(&stored, note("c"), &["NOTE:a", "NOTE:b"], &["NOTE:c"]);
    }

    #[test]
    fn labels_are_read_as_they_are_written() {
        let new = |list: &List, text: &str| {
            let mut card = Card::parse(STORED);
            let mut prop = Prop::new(list.property, "1".into());
            set_label(&mut card, None, &mut prop, text, list).unwrap();
            card.put(None, prop);
            let text = card.finish(STORED).unwrap();
            let shown = contact(&text);
            shown[list.field].as_array().unwrap().last().unwrap()["label"].clone()
        };
        for (text, list, expected) in [
            ("home", &EMAILS, "home"),
            ("Work", &EMAILS, "work"),
            // A mobile email address is the user's own label.
            ("mobile", &EMAILS, "mobile"),
            ("Mobile", &EMAILS, "Mobile"),
            ("Mobile", &PHONES, "mobile"),
            ("fax home", &PHONES, "home fax"),
            ("work boat", &PHONES, "work boat"),
            ("", &PHONES, ""),
        ] {
            assert_eq!(new(list, text), expected, "{text:?}");
        }
    }

    /// The written-out name follows its parts, and the parts the tools do
    /// not set stay in it.
    #[test]
    fn a_name_written_out_follows_its_parts() {
        let name = |given: Option<&str>, surname: Option<&str>| Fields {
            given_name: given.map(Into::into),
            surname: surname.map(Into::into),
            ..Default::default()
        };
        changes(
            STORED,
            name(None, Some("Byron")),
            &["N:Lovelace;Ada;King;Dr.;MP", "FN:Dr. Ada King Lovelace MP"],
            &["N:Byron;Ada;King;Dr.;MP", "FN:Dr. Ada King Byron MP"],
        );
        // Any order and any addition of the user's own is kept.
        for (n, full, given, surname, new) in [
            ("Wu;Li;;;", "Wu Li", Some("Mei"), None, "Wu Mei"),
            (
                "Lovelace;Ada;;;",
                "Lovelace, Ada",
                None,
                Some("Byron"),
                "Byron, Ada",
            ),
            ("Lovelace;Ada;;;", "Lovelace, Ada", None, Some(""), "Ada"),
            (
                "Lovelace;Ada;;;",
                "Lovelace, Ada",
                Some(""),
                None,
                "Lovelace",
            ),
            (
                "Wu;Li;;;",
                "Wu Li (Chess)",
                Some("Wu"),
                Some("Li"),
                "Li Wu (Chess)",
            ),
            // Not a word of its own, twice there, or not there at all.
            ("Li;An;;;", "An Lind", None, Some("Wu"), "An Lind"),
            ("An;An;;;", "An, An", None, Some("Wu"), "An, An"),
            ("Wu;Li;;;", "Coach", Some("Mei"), None, "Coach"),
            ("Wu;Li;;;", "Coach", Some(""), Some(""), "Coach"),
            ("Wu;Li;;;", "Li Wu", Some(""), None, "Wu"),
            (";Li;;;", "Li", None, Some("Wu"), "Li Wu"),
        ] {
            let stored = card(&[&format!("N:{n}"), &format!("FN:{full}")]);
            let after = contact(&edited(&stored, name(given, surname)));
            assert_eq!(after["name"], new, "{full} {given:?} {surname:?}");
            if let Some(surname) = surname {
                assert_eq!(after["surname"], surname);
            }
        }
        // How it was sorted and put together was about the old name.
        let stored = card(&[
            "N;SORT-AS=\"Wu,Li\";JSCOMPS=\";0;1\";LANGUAGE=zh:Wu;Li;;;;x;y",
            "FN:Wu Li",
        ]);
        let new = &["N;LANGUAGE=zh:Wu;Mei;;;;x;y", "FN:Wu Mei"];
        assert_eq!(diff(&stored, name(Some("Mei"), None)).1, new);
    }

    #[test]
    fn a_name_that_is_not_split_needs_both_parts() {
        for stored in [
            card(&["FN:Ada Lovelace"]),
            card(&["N:;;;;", "FN:Ada Lovelace"]),
        ] {
            let surname = || Fields {
                surname: some("Byron"),
                ..Default::default()
            };
            invalid(&stored, surname());
            let both = Fields {
                given_name: some("Ada"),
                ..surname()
            };
            let after = edited(&stored, both);
            assert!(after.contains("\r\nN:Byron;Ada;;;\r\n"), "{after}");
            assert!(after.contains("\r\nFN:Ada Byron\r\n"), "{after}");
            // Other fields do not ask for it.
            let other = Fields {
                note: some("x"),
                organization: some("O"),
                ..Default::default()
            };
            changes(&stored, other, &[], &["ORG:O", "NOTE:x"]);
        }
    }

    /// A contact without a name of its own is called by its organisation,
    /// also when that changes.
    #[test]
    fn an_organisation_is_a_name() {
        let of = |name: &str| Fields {
            organization: some(name),
            ..Default::default()
        };
        let shop = new(&of("Engines Ltd"), "u", now()).unwrap();
        assert!(
            shop.contains("\r\nFN:Engines Ltd\r\nORG:Engines Ltd\r\n"),
            "{shop}"
        );
        let gone = ["FN:Engines Ltd", "ORG:Engines Ltd"];
        changes(
            &shop,
            of("Looms Ltd"),
            &gone,
            &["FN:Looms Ltd", "ORG:Looms Ltd"],
        );
        invalid(&shop, of(""));
        let named = Fields {
            surname: some("Wu"),
            ..Default::default()
        };
        changes(&shop, named, &["FN:Engines Ltd"], &["FN:Wu", "N:Wu;;;;"]);
        // A company with the name of a person stays called by its own.
        let company = card(&["N:Wu;Li;;;", "FN:Looms", "ORG:Looms", "X-ABShowAs:COMPANY"]);
        changes(
            &company,
            of("Mills"),
            &["FN:Looms", "ORG:Looms"],
            &["FN:Mills", "ORG:Mills"],
        );
        assert_eq!(contact(&edited(&company, of("")))["name"], "Li Wu");
    }

    #[test]
    fn a_contact_needs_a_name_only_when_the_name_is_changed() {
        let blank = Fields {
            given_name: some(" "),
            note: some("x"),
            ..Default::default()
        };
        for fields in [Fields::default(), blank] {
            let out = new(&fields, "u", now());
            assert!(matches!(out, Err(ToolError::InvalidArgument(_))), "{out:?}");
        }
        let nameless = card(&["EMAIL:a@example.org"]);
        assert_eq!(contact(&nameless)["name"], "a@example.org");
        let note = Fields {
            note: some("x"),
            ..Default::default()
        };
        changes(&nameless, note, &[], &["NOTE:x"]);
        let none = Fields {
            given_name: some(""),
            surname: some(""),
            ..Default::default()
        };
        invalid(&card(&["N:Wu;Li;;;", "FN:Li Wu"]), none);
    }

    #[test]
    fn a_group_is_recognised() {
        for line in ["KIND:group", "X-ADDRESSBOOKSERVER-KIND:Group"] {
            assert!(is_group(&card(&["FN:Birds", line])));
        }
        assert!(!is_group(STORED) && !is_group(&card(&["FN:group", "KIND:org"])));
        let entry = Found::of("g".into(), &card(&["FN:Birds", "KIND:group"])).entry;
        assert_eq!(entry["kind"], "group");
    }

    #[test]
    fn a_search_finds_words_in_part_and_numbers_in_any_notation() {
        let found = Found::of("b".into(), STORED);
        for text in [
            "",
            "  ",
            "ada",
            "LOVE",
            "ada engines",
            "countess analysis",
            "loom",
            "london n1",
            "0170 1234567",
            "01701234567",
            "+49 170 1234567",
            "0049 (0)170/123-4567",
            "0170\u{A0}123\u{202F}4567",
            "0170\u{2011}1234567",
            "\u{202A}01701234567\u{202C}",
            "1234567",
            "+49 30 555",
            "030 555",
            "Programmer",
        ] {
            assert!(found.matches(text), "{text:?}");
        }
        for text in [
            "bob",
            "ada bob",
            "0171 1234567",
            "999",
            "photo",
            "base64",
            "Boat",
            "Author",
            "pref",
            "+1 999 5551234",
        ] {
            assert!(!found.matches(text), "{text:?}");
        }
        assert_eq!(
            found.entry,
            json!({
                "id": "b", "name": "Dr. Ada King Lovelace MP", "organization": "Engines Ltd",
                "job_title": "Programmer",
                "email_addresses": ["ada@example.org", "ada@engines.example"],
                "phones": ["0170 1234567", "+49 30 555"],
            })
        );
        // An accent as part of its letter or as a mark after it.
        for (stored, asked) in [("Jo\u{308}rg", "j\u{F6}rg"), ("J\u{F6}rg", "jo\u{308}rg")] {
            let found = Found::of("j".into(), &card(&[&format!("FN:{stored}")]));
            assert!(found.matches(asked), "{asked}");
        }
    }

    /// The largest contact there can be fits a result, every character of
    /// it a quote that takes two; and so does a page of search entries.
    #[test]
    fn the_largest_contact_fits_a_result() {
        let long = "\"".repeat(NOTE_CHARS * 2);
        let all = [long.as_str(); 7].join(";");
        let mut lines = vec![format!("N:{all}"), format!("FN:{long}")];
        for i in 0..50 {
            lines.push(format!("NICKNAME:{long}"));
            lines.push(format!("ORG:{all}"));
            lines.push(format!("TITLE:{long}"));
            for (name, value) in [("EMAIL", &long), ("TEL", &long), ("ADR", &all)] {
                lines.push(format!("{name}{i}.{name}:{value}"));
                lines.push(format!("{name}{i}.X-ABLabel:{long}"));
            }
            lines.push(format!("URL:{long}"));
            lines.push(format!("NOTE:{long}"));
            lines.push(format!("X-{i}{long}:1"));
        }
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let largest = card(&lines);
        let out = contact(&largest);
        assert_eq!(out["note_truncated"], true);
        assert_eq!(out["addresses"][19]["country"].as_str().unwrap().len(), 153);
        let chars = out.to_string().chars().count();
        // And the content warning, the id and the etag before it.
        assert!(chars + 1_400 < crate::tools::RESULT_BUDGET_CHARS, "{chars}");
        let entry = Found::of("x".into(), &largest).entry.to_string().len();
        assert!(entry < 10_000, "{entry}");
    }
}
