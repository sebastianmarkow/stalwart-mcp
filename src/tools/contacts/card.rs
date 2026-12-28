//! A contact as Stalwart's JMAP gives it (a JSContact card, RFC 9553), as
//! the tools show it, and the patch that turns one into another. Nothing
//! here asks Stalwart.
//!
//! What a result shows is bounded so that the largest contact fits the
//! result budget: `LIST_MAX` entries of a list, `TEXT_CHARS` characters of
//! a field, `NOTE_CHARS` of the note. What a tool writes has the same
//! bounds, so nothing is written that cannot be read back.

use serde_json::{Map, Value, json};
use sha2::Digest;

use crate::error::ToolError;
use crate::text::{cut, has_invisible, is_address, strip_invisible};
use crate::tools::mail_write::unprintable;

/// Entries of one list: addresses of each kind, links.
pub(super) const LIST_MAX: usize = 20;
/// Characters of one field.
pub(super) const TEXT_CHARS: usize = 150;
/// Characters of the note.
pub(super) const NOTE_CHARS: usize = 8_000;

/// Properties of a card that a result shows, or that say nothing about the
/// person. `other_fields` names every other one.
const KNOWN: [&str; 21] = [
    "@type",
    "version",
    "id",
    "uid",
    "prodId",
    "created",
    "updated",
    "language",
    "addressBookIds",
    "kind",
    "name",
    "nicknames",
    "organizations",
    "titles",
    "emails",
    "phones",
    "addresses",
    "anniversaries",
    "notes",
    "links",
    "members",
];

/// The parts of a name in the order they are written in, unless the card
/// says that its own order counts.
const NAME_ORDER: [&str; 7] = [
    "title",
    "given",
    "given2",
    "surname",
    "surname2",
    "generation",
    "credential",
];

/// The labels with a meaning in a card: (word, property, value). Any other
/// label is the user's own text.
const LABELS: [(&str, &str, &str); 4] = [
    ("home", "contexts", "private"),
    ("work", "contexts", "work"),
    ("mobile", "features", "mobile"),
    ("fax", "features", "fax"),
];

/// The year Apple's address books store for a birthday without one.
const APPLE_NO_YEAR: u64 = 1604;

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
fn shown(v: &Value) -> String {
    cut(
        strip_invisible(v.as_str().unwrap_or_default()).trim(),
        TEXT_CHARS,
    )
}

/// The entries of a property that maps ids to objects, in their order.
fn entries<'a>(card: &'a Value, property: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    card[property].as_object().into_iter().flatten()
}

/// The parts of a name or an address of this kind, as one text.
fn component(of: &Value, kind: &str) -> String {
    let parts = of["components"].as_array().into_iter().flatten();
    let values: Vec<&str> = parts
        .filter(|c| c["kind"] == kind)
        .filter_map(|c| c["value"].as_str())
        .collect();
    values.join(" ")
}

/// The name written out, from its parts.
fn full_name(name: &Value) -> String {
    let rank = |c: &&Value| NAME_ORDER.iter().position(|k| c["kind"] == *k);
    let mut parts: Vec<&Value> = name["components"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    parts.retain(|c| rank(c).is_some());
    if name["isOrdered"] != true {
        parts.sort_by_key(rank);
    }
    let values: Vec<&str> = parts.iter().filter_map(|c| c["value"].as_str()).collect();
    values.join(" ")
}

fn has_parts(name: &Value) -> bool {
    name["components"].as_array().is_some_and(|c| !c.is_empty())
}

/// The organisation of the card and its department: those of the first
/// entry.
fn organization(card: &Value) -> (String, String) {
    let Some((_, first)) = entries(card, "organizations").next() else {
        return Default::default();
    };
    let units = first["units"].as_array().into_iter().flatten();
    let units: Vec<&str> = units.filter_map(|u| u["name"].as_str()).collect();
    (shown(&first["name"]), shown(&json!(units.join("; "))))
}

/// What the contact is called: its name, or what stands in for one.
fn display_name(card: &Value) -> String {
    let nickname = entries(card, "nicknames").next().map(|(_, n)| &n["name"]);
    let email = entries(card, "emails").next().map(|(_, e)| &e["address"]);
    let candidates = [
        shown(&card["name"]["full"]),
        shown(&json!(full_name(&card["name"]))),
        organization(card).0,
        nickname.map(shown).unwrap_or_default(),
        email.map(shown).unwrap_or_default(),
    ];
    let mut named = candidates.into_iter().filter(|c| !c.is_empty());
    named.next().unwrap_or_default()
}

/// The label of an email address, a number or a postal address.
fn label(entry: &Value) -> String {
    let own = shown(&entry["label"]);
    if !own.is_empty() {
        // How Apple's address books write their built-in labels.
        let built_in = own
            .strip_prefix("_$!<")
            .and_then(|l| l.strip_suffix(">!$_"));
        return built_in.unwrap_or(&own).to_string();
    }
    let words = LABELS
        .iter()
        .filter(|(_, of, name)| entry[*of][*name] == true);
    words
        .map(|(word, _, _)| *word)
        .collect::<Vec<_>>()
        .join(" ")
}

fn show_email(entry: &Value) -> Value {
    json!({"address": shown(&entry["address"])})
}

fn show_phone(entry: &Value) -> Value {
    json!({"number": shown(&entry["number"])})
}

fn show_address(entry: &Value) -> Value {
    let named = ["postcode", "locality", "region", "country", "separator"];
    // Whatever is no field of its own belongs to the street.
    let parts = entry["components"].as_array().into_iter().flatten();
    let street: Vec<&str> = parts
        .filter(|c| !named.iter().any(|k| c["kind"] == *k))
        .filter_map(|c| c["value"].as_str())
        .collect();
    let part = |kind| shown(&json!(component(entry, kind)));
    let mut out = json!({
        "street": shown(&json!(street.join(" "))),
        "postcode": part("postcode"),
        "city": part("locality"),
        "region": part("region"),
        "country": part("country"),
    });
    if !has_parts(entry) {
        out["street"] = json!(shown(&entry["full"]));
    }
    out
}

/// One list of the card, each entry as `show` has it and with its label.
fn show_list(card: &Value, property: &str, show: fn(&Value) -> Value) -> Vec<Value> {
    let listed = entries(card, property).take(LIST_MAX);
    listed
        .map(|(_, entry)| {
            let mut out = show(entry);
            out["label"] = json!(label(entry));
            out
        })
        .collect()
}

/// The birthday entry of the card.
fn birth(card: &Value) -> Option<(&String, &Value)> {
    entries(card, "anniversaries").find(|(_, a)| a["kind"] == "birth")
}

/// A birthday as `YYYY-MM-DD`, or `--MM-DD` without a year; as much of it
/// as the card has.
fn show_birthday(date: &Value) -> String {
    if let Some(utc) = date["utc"].as_str() {
        return utc.chars().take(10).collect();
    }
    let part = |name: &str| date[name].as_u64();
    let year = part("year").filter(|y| *y != APPLE_NO_YEAR);
    match (year, part("month"), part("day")) {
        (Some(y), Some(m), Some(d)) => format!("{y:04}-{m:02}-{d:02}"),
        (None, Some(m), Some(d)) => format!("--{m:02}-{d:02}"),
        (Some(y), Some(m), None) => format!("{y:04}-{m:02}"),
        (Some(y), None, _) => format!("{y:04}"),
        _ => String::new(),
    }
}

/// The text of every note of the card.
fn note(card: &Value) -> String {
    let notes: Vec<&str> = entries(card, "notes")
        .filter_map(|(_, n)| n["note"].as_str())
        .collect();
    strip_invisible(&notes.join("\n\n"))
}

/// What the card holds and a result does not show, by property.
fn other_fields(card: &Value) -> Vec<String> {
    let more = |property: &str, shown: usize| entries(card, property).count() > shown;
    let births = usize::from(birth(card).is_some());
    let mut out: Vec<String> = card
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, _)| name)
        .filter(|name| !KNOWN.contains(&name.as_str()))
        .map(|name| shown(&json!(name)))
        .collect();
    for (property, shown) in [
        ("organizations", 1),
        ("titles", 1),
        ("anniversaries", births),
        ("emails", LIST_MAX),
        ("phones", LIST_MAX),
        ("addresses", LIST_MAX),
        ("links", LIST_MAX),
        ("members", 0),
    ] {
        if more(property, shown) {
            out.push(property.to_string());
        }
    }
    out.truncate(LIST_MAX);
    out
}

/// The etag of a card: a digest of all of it, so any change to the contact
/// by anyone gives it another. JMAP has none of its own for one object.
pub(super) fn etag(card: &Value) -> String {
    let mut card = card.clone();
    card.sort_all_objects();
    let digest = sha2::Sha256::digest(card.to_string().as_bytes());
    crate::keys::hex(&digest[..16])
}

/// A contact in full, as get_contact returns it.
pub(super) fn contact(card: &Value) -> Value {
    let (organization, department) = organization(card);
    let note = note(card);
    let texts = |property: &str, field: &str| -> Vec<String> {
        let listed = entries(card, property).take(LIST_MAX);
        listed.map(|(_, entry)| shown(&entry[field])).collect()
    };
    let mut out = json!({
        "id": card["id"],
        "etag": etag(card),
        "name": display_name(card),
        "given_name": shown(&json!(component(&card["name"], "given"))),
        "surname": shown(&json!(component(&card["name"], "surname"))),
        "nicknames": texts("nicknames", "name"),
        "organization": organization,
        "department": department,
        "job_title": texts("titles", "name").first(),
        "email_addresses": show_list(card, "emails", show_email),
        "phones": show_list(card, "phones", show_phone),
        "addresses": show_list(card, "addresses", show_address),
        "birthday": birth(card).map(|(_, b)| show_birthday(&b["date"])),
        "links": texts("links", "uri"),
        "note": cut(&note, NOTE_CHARS),
        "other_fields": other_fields(card),
    });
    if note.chars().count() > NOTE_CHARS {
        out["note_truncated"] = json!(true);
    }
    if card["kind"].is_string() && card["kind"] != "individual" {
        out["kind"] = json!(shown(&card["kind"]));
    }
    out
}

// ---- searching --------------------------------------------------------------

/// Addresses and numbers of each kind in one search entry.
const ENTRY_LIST_MAX: usize = 5;

/// A contact as a search finds and lists it.
pub(super) struct Found {
    /// The name in lower case, then the id: the order of the results.
    pub(super) order: (String, String),
    text: String,
    numbers: Vec<String>,
    pub(super) entry: Value,
}

impl Found {
    pub(super) fn of(card: &Value) -> Found {
        let mut text = Vec::new();
        for property in SEARCHED {
            strings(&card[property], &mut text);
        }
        let list = |property: &str, field: &str| -> Vec<String> {
            let listed = entries(card, property).take(ENTRY_LIST_MAX);
            listed.map(|(_, entry)| shown(&entry[field])).collect()
        };
        let name = display_name(card);
        let id = card["id"].as_str().unwrap_or_default().to_string();
        let numbers = entries(card, "phones").filter_map(|(_, p)| p["number"].as_str());
        Found {
            order: (name.to_lowercase(), id),
            text: text.join("\n").to_lowercase(),
            numbers: numbers.map(digits).collect(),
            entry: json!({
                "id": card["id"],
                "name": name,
                "organization": organization(card).0,
                "job_title": list("titles", "name").first(),
                "email_addresses": list("emails", "address"),
                "phones": list("phones", "number"),
            }),
        }
    }

    /// Whether every word of `text` is somewhere in the contact, or `text`
    /// is a phone number of it, however either is written.
    pub(super) fn matches(&self, text: &str) -> bool {
        let text = text.to_lowercase();
        text.split_whitespace().all(|word| self.text.contains(word))
            || is_number(&text) && self.numbers.iter().any(|n| same_number(n, &digits(&text)))
    }
}

/// The properties a search reads and looks in.
pub(super) const SEARCHED: [&str; 8] = [
    "name",
    "nicknames",
    "organizations",
    "titles",
    "emails",
    "phones",
    "addresses",
    "notes",
];

/// Every text in `v`, but for those that name a kind or a type.
fn strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|i| strings(i, out)),
        Value::Object(fields) => fields
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "@type" | "kind"))
            .for_each(|(_, v)| strings(v, out)),
        _ => {}
    }
}

/// Digits a text needs to be looked for as a phone number.
const NUMBER_DIGITS: usize = 4;

fn is_number(text: &str) -> bool {
    let written_with = |c: char| c.is_ascii_digit() || " +-/().".contains(c);
    text.chars().all(written_with)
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

/// An entry of a list as the caller gave it.
struct Given {
    /// As a result would show it, without its label.
    shown: Value,
    label: Option<String>,
    /// As it is stored when it is new.
    entry: Value,
}

/// `text` without white space around it.
fn trimmed(text: &Option<String>) -> &str {
    text.as_deref().unwrap_or_default().trim()
}

fn given_emails(emails: &[Email]) -> Result<Vec<Given>, ToolError> {
    check_count("email_addresses", emails.len())?;
    let given = |e: &Email| {
        let address = e.address.trim();
        if !is_address(address) || address.chars().count() > TEXT_CHARS {
            return Err(ToolError::invalid(format!(
                "email_addresses: an address needs exactly one @, no white space, and at most \
                 {TEXT_CHARS} characters"
            )));
        }
        check_line("email_addresses: a label", trimmed(&e.label))?;
        let entry = json!({"address": address});
        Ok(Given {
            shown: show_email(&entry),
            label: e.label.clone(),
            entry,
        })
    };
    emails.iter().map(given).collect()
}

fn given_phones(phones: &[Phone]) -> Result<Vec<Given>, ToolError> {
    check_count("phones", phones.len())?;
    let given = |p: &Phone| {
        let number = p.number.trim();
        check_line("phones: a number", number)?;
        check_line("phones: a label", trimmed(&p.label))?;
        if !number.contains(|c: char| c.is_ascii_digit()) {
            return Err(ToolError::invalid("phones: a number needs a digit"));
        }
        let entry = json!({"number": number});
        Ok(Given {
            shown: show_phone(&entry),
            label: p.label.clone(),
            entry,
        })
    };
    phones.iter().map(given).collect()
}

fn given_addresses(addresses: &[Address]) -> Result<Vec<Given>, ToolError> {
    check_count("addresses", addresses.len())?;
    let given = |a: &Address| {
        check_lines("addresses: a street", trimmed(&a.street), TEXT_CHARS)?;
        for (field, text) in [
            ("addresses: a postcode", &a.postcode),
            ("addresses: a city", &a.city),
            ("addresses: a region", &a.region),
            ("addresses: a country", &a.country),
            ("addresses: a label", &a.label),
        ] {
            check_line(field, trimmed(text))?;
        }
        let components: Vec<Value> = [
            ("name", &a.street),
            ("locality", &a.city),
            ("region", &a.region),
            ("postcode", &a.postcode),
            ("country", &a.country),
        ]
        .into_iter()
        .filter(|(_, text)| !trimmed(text).is_empty())
        .map(|(kind, text)| json!({"kind": kind, "value": trimmed(text)}))
        .collect();
        if components.is_empty() {
            return Err(ToolError::invalid("addresses: an address needs a field"));
        }
        let entry = json!({"components": components});
        Ok(Given {
            shown: show_address(&entry),
            label: a.label.clone(),
            entry,
        })
    };
    addresses.iter().map(given).collect()
}

/// Gives an entry another label. What else it says about itself stays.
fn set_label(entry: &mut Value, label: &str, property: &str) {
    let usable = |of: &str| of == "contexts" || property == "phones";
    let words: Vec<&str> = label.split_whitespace().collect();
    let known: Option<Vec<_>> = words
        .iter()
        .map(|word| {
            let same = |l: &&(&str, &str, &str)| l.0.eq_ignore_ascii_case(word) && usable(l.1);
            LABELS.iter().find(same)
        })
        .collect();
    let Some(entry) = entry.as_object_mut() else {
        return;
    };
    entry.remove("label");
    for (_, of, name) in LABELS {
        if let Some(Value::Object(set)) = entry.get_mut(of) {
            set.remove(name);
            if set.is_empty() {
                entry.remove(of);
            }
        }
    }
    match known {
        Some(known) => {
            for (_, of, name) in known {
                entry.entry(*of).or_insert_with(|| json!({}))[*name] = json!(true);
            }
        }
        None => {
            entry.insert("label".into(), json!(label));
        }
    }
}

/// The changes to a card, as the patch of a JMAP `/set`: a path to what
/// changes, with its new value, or null to remove it. A property the card
/// does not have is set as a whole. Of one it has, only the entries that
/// change are named: what someone else adds at the same moment stays.
struct Patch<'a> {
    card: &'a Value,
    changes: Map<String, Value>,
}

impl Patch<'_> {
    /// Sets the entries of `property` named by `changes`; an entry that is
    /// null is removed. An entry without an id is new.
    fn entries(&mut self, property: &str, changes: Vec<(Option<&String>, Value)>) {
        let stored = self.card[property].as_object();
        let stored = stored.filter(|s| !s.is_empty());
        let mut free = (1..).map(|n| format!("n{n}")).filter(|id| {
            // An id the card has is not given twice.
            stored.is_none_or(|s| !s.contains_key(id))
        });
        let changes: Vec<(String, Value)> = changes
            .into_iter()
            .filter_map(|(id, entry)| Some((id.cloned().or_else(|| free.next())?, entry)))
            .collect();
        if stored.is_none() {
            if !changes.is_empty() {
                let all: Map<String, Value> = changes.into_iter().collect();
                self.changes.insert(property.into(), Value::Object(all));
            }
            return;
        }
        for (id, entry) in changes {
            // The id as a part of a JSON pointer.
            let id = id.replace('~', "~0").replace('/', "~1");
            self.changes.insert(format!("{property}/{id}"), entry);
        }
    }

    /// Makes the list `property` the one given. An entry that is there
    /// already stays, with everything the tools do not show of it.
    fn list(
        &mut self,
        property: &str,
        given: Vec<Given>,
        show: fn(&Value) -> Value,
    ) -> Result<(), ToolError> {
        let mut stored: Vec<(&String, &Value)> = entries(self.card, property).collect();
        if stored.len() > LIST_MAX {
            return Err(ToolError::refused(
                "too_many_entries",
                format!(
                    "this contact has more than {LIST_MAX} {property}, so not all of them are \
                     shown; change them in an address book"
                ),
            ));
        }
        let mut changes = Vec::new();
        for g in given {
            let wanted = g.label.as_deref().map(str::trim);
            let same = |with_label: bool| {
                stored.iter().position(|(_, entry)| {
                    show(entry) == g.shown && (!with_label || wanted == Some(&label(entry)))
                })
            };
            match same(true).or_else(|| same(false)) {
                Some(at) => {
                    let (id, entry) = stored.remove(at);
                    if let Some(wanted) = wanted.filter(|w| *w != label(entry)) {
                        let mut entry = entry.clone();
                        set_label(&mut entry, wanted, property);
                        changes.push((Some(id), entry));
                    }
                }
                None => {
                    let mut entry = g.entry;
                    if let Some(wanted) = wanted.filter(|w| !w.is_empty()) {
                        set_label(&mut entry, wanted, property);
                    }
                    changes.push((None, entry));
                }
            }
        }
        changes.extend(stored.into_iter().map(|(id, _)| (Some(id), Value::Null)));
        self.entries(property, changes);
        Ok(())
    }

    fn organization(&mut self, fields: &Fields) {
        let (name, department) = organization(self.card);
        let first = entries(self.card, "organizations").next();
        let mut entry = first.map_or_else(|| json!({}), |(_, o)| o.clone());
        let mut changed = false;
        for (field, wanted, now) in [
            ("name", &fields.organization, &name),
            ("units", &fields.department, &department),
        ] {
            let Some(wanted) = wanted.as_deref().map(str::trim).filter(|w| w != now) else {
                continue;
            };
            changed = true;
            if let Some(entry) = entry.as_object_mut() {
                entry.remove(field);
            }
            if !wanted.is_empty() {
                entry[field] = match field {
                    "units" => json!([{"name": wanted}]),
                    _ => json!(wanted),
                };
            }
        }
        if changed {
            let empty = entry["name"].is_null() && entry["units"].is_null();
            let entry = if empty { Value::Null } else { entry };
            self.entries("organizations", vec![(first.map(|(id, _)| id), entry)]);
        }
    }

    /// The name, which also follows the organisation: a contact without a
    /// name of its own is called by it.
    fn name(&mut self, fields: &Fields) -> Result<(), ToolError> {
        let asked = [&fields.given_name, &fields.surname, &fields.organization];
        if asked.iter().all(|field| field.is_none()) && self.card.is_object() {
            return Ok(());
        }
        let stored = &self.card["name"];
        let old_organization = organization(self.card).0;
        let organization = match &fields.organization {
            Some(new) => new.trim(),
            None => old_organization.as_str(),
        };
        let full = shown(&stored["full"]);
        let own_name = has_parts(stored) || !full.is_empty() && full != old_organization;
        let wanted: Vec<(&str, &str)> =
            [("given", &fields.given_name), ("surname", &fields.surname)]
                .into_iter()
                .filter_map(|(kind, text)| Some((kind, text.as_deref()?.trim())))
                .filter(|(kind, text)| shown(&json!(component(stored, kind))) != *text)
                .collect();
        if wanted.is_empty() && own_name {
            return Ok(());
        }
        if own_name
            && !has_parts(stored)
            && !(fields.given_name.is_some() && fields.surname.is_some())
        {
            return Err(ToolError::invalid(
                "this contact has a name that is not split up: give given_name and surname \
                 together",
            ));
        }

        let mut name = if stored.is_object() {
            stored.clone()
        } else {
            json!({})
        };
        let mut parts = name["components"].as_array().cloned().unwrap_or_default();
        for (kind, text) in wanted {
            let at = parts.iter().position(|c| c["kind"] == kind);
            parts.retain(|c| c["kind"] != kind);
            if text.is_empty() {
                continue;
            }
            let rank = |c: &Value| NAME_ORDER.iter().position(|k| c["kind"] == *k);
            let part = json!({"kind": kind, "value": text});
            let before = parts.iter().position(|c| rank(c) > rank(&part));
            let at = at.or(before).unwrap_or(parts.len());
            parts.insert(at.min(parts.len()), part);
        }
        name["components"] = json!(parts);
        let mut full = full_name(&name);
        if full.is_empty() {
            full = organization.to_string();
        }
        if full.is_empty() {
            return Err(ToolError::invalid(
                "a contact needs a given_name, a surname or an organization",
            ));
        }
        name["full"] = json!(full);
        if let Some(name) = name.as_object_mut() {
            // It sorts by the name it had.
            name.remove("sortAs");
            if parts.is_empty() {
                name.remove("components");
                name.remove("isOrdered");
            }
        }
        if name != *stored {
            self.changes.insert("name".into(), name);
        }
        Ok(())
    }

    fn job_title(&mut self, title: &str) {
        let first = entries(self.card, "titles").next();
        if first.map(|(_, t)| shown(&t["name"])).unwrap_or_default() == title {
            return;
        }
        let entry = if title.is_empty() {
            Value::Null
        } else {
            let mut entry = first.map_or_else(|| json!({}), |(_, t)| t.clone());
            entry["name"] = json!(title);
            entry
        };
        self.entries("titles", vec![(first.map(|(id, _)| id), entry)]);
    }

    fn birthday(&mut self, text: &str) -> Result<(), ToolError> {
        let stored = birth(self.card);
        let now = stored.map(|(_, b)| show_birthday(&b["date"]));
        if now.unwrap_or_default() == text {
            return Ok(());
        }
        let entry = if text.is_empty() {
            Value::Null
        } else {
            let mut entry = stored.map_or_else(|| json!({"kind": "birth"}), |(_, b)| b.clone());
            entry["date"] = parse_birthday(text)?;
            entry
        };
        self.entries("anniversaries", vec![(stored.map(|(id, _)| id), entry)]);
        Ok(())
    }

    fn note(&mut self, text: &str) {
        if note(self.card) == text {
            return;
        }
        let mut stored = entries(self.card, "notes").map(|(id, _)| Some(id));
        let mut changes = Vec::new();
        if !text.is_empty() {
            changes.push((stored.next().flatten(), json!({"note": text})));
        }
        changes.extend(stored.map(|id| (id, Value::Null)));
        self.entries("notes", changes);
    }
}

/// Reads `YYYY-MM-DD`, or `--MM-DD` for a birthday without a year.
fn parse_birthday(text: &str) -> Result<Value, ToolError> {
    use chrono::Datelike;
    // A leap year, so the 29th of February is a day without a year too.
    let (date, year) = match text.strip_prefix("--") {
        Some(day) => (format!("2000-{day}"), false),
        None => (text.to_string(), true),
    };
    let day = Some(&date)
        .filter(|d| d.len() == 10)
        .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
        .ok_or_else(|| {
            ToolError::invalid("birthday is a date, YYYY-MM-DD, or --MM-DD without the year")
        })?;
    let mut out = json!({"@type": "PartialDate", "month": day.month(), "day": day.day()});
    if year {
        out["year"] = json!(day.year());
    }
    Ok(out)
}

/// The patch that makes `card` what `fields` say, checked against the rules
/// for what is written. Empty when the card is so already. On an empty card
/// it is the new contact.
pub(super) fn patch(card: &Value, fields: &Fields) -> Result<Map<String, Value>, ToolError> {
    for (field, text) in [
        ("given_name", &fields.given_name),
        ("surname", &fields.surname),
        ("organization", &fields.organization),
        ("department", &fields.department),
        ("job_title", &fields.job_title),
    ] {
        check_line(field, trimmed(text))?;
    }
    check_lines("note", trimmed(&fields.note), NOTE_CHARS)?;

    let changes = Map::new();
    let mut patch = Patch { card, changes };
    patch.name(fields)?;
    patch.organization(fields);
    if let Some(title) = &fields.job_title {
        patch.job_title(title.trim());
    }
    if let Some(emails) = &fields.emails {
        patch.list("emails", given_emails(emails)?, show_email)?;
    }
    if let Some(phones) = &fields.phones {
        patch.list("phones", given_phones(phones)?, show_phone)?;
    }
    if let Some(addresses) = &fields.addresses {
        patch.list("addresses", given_addresses(addresses)?, show_address)?;
    }
    if let Some(birthday) = &fields.birthday {
        patch.birthday(birthday.trim())?;
    }
    if let Some(note) = &fields.note {
        patch.note(note.trim());
    }
    Ok(patch.changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A contact as an iPhone writes it, as Stalwart returns it.
    fn stored() -> Value {
        json!({
            "@type": "Card", "version": "1.0", "id": "b", "uid": "u",
            "prodId": "-//Apple Inc.//iPhone OS 26.0//EN",
            "updated": "2026-01-02T03:04:05Z",
            "addressBookIds": {"b": true},
            "name": {
                "components": [
                    {"kind": "surname", "value": "Lovelace"},
                    {"kind": "given", "value": "Ada"},
                    {"kind": "given2", "value": "King"},
                    {"kind": "title", "value": "Dr."}
                ],
                "full": "Dr. Ada King Lovelace"
            },
            "nicknames": {"k1": {"name": "Countess"}},
            "organizations": {"k1": {"name": "Engines Ltd", "units": [{"name": "Analysis"}]}},
            "titles": {"k1": {"name": "Programmer", "kind": "title"}},
            "emails": {
                "k1": {"address": "ada@example.org", "contexts": {"private": true}, "pref": 1},
                "k2": {"address": "ada@engines.example", "label": "_$!<Other>!$_"}
            },
            "phones": {
                "k1": {"number": "0170 1234567", "features": {"mobile": true, "voice": true}, "pref": 1},
                "k2": {"number": "+49 30 555", "label": "Boat"}
            },
            "addresses": {"k1": {
                "contexts": {"private": true},
                "timeZone": "Europe/London",
                "components": [
                    {"kind": "name", "value": "Elm Street 5\nBack door"},
                    {"kind": "locality", "value": "London"},
                    {"kind": "postcode", "value": "N1"},
                    {"kind": "country", "value": "UK"}
                ]
            }},
            "anniversaries": {
                "k1": {"kind": "birth", "date": {"@type": "PartialDate", "year": 1815, "month": 12, "day": 10}},
                "k2": {"kind": "wedding", "date": {"@type": "PartialDate", "year": 1835}}
            },
            "notes": {"k1": {"note": "Likes looms\nand numbers"}},
            "links": {"k1": {"uri": "https://engines.example"}},
            "media": {"k1": {"kind": "photo", "blobId": "x"}}
        })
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

    fn patched(card: &Value, fields: Fields) -> Value {
        Value::Object(patch(card, &fields).unwrap())
    }

    fn invalid(card: &Value, fields: Fields) -> String {
        match patch(card, &fields) {
            Err(ToolError::InvalidArgument(m)) => m,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_contact_is_shown_in_full() {
        let mut out = contact(&stored());
        // A field named as the list of a list tool would be taken for it.
        for list in crate::usage::LISTS {
            assert!(out.get(list).is_none(), "{list}");
        }
        assert_eq!(out["etag"].as_str().unwrap().len(), 32);
        out.as_object_mut().unwrap().remove("etag");
        assert_eq!(
            out,
            json!({
                "id": "b",
                "name": "Dr. Ada King Lovelace",
                "given_name": "Ada",
                "surname": "Lovelace",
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
                "note": "Likes looms\nand numbers",
                "other_fields": ["media", "anniversaries"],
            })
        );
    }

    #[test]
    fn birthdays_are_shown_as_far_as_they_are_known() {
        for (date, expected) in [
            (json!({"year": 1980, "month": 2, "day": 3}), "1980-02-03"),
            (json!({"month": 2, "day": 3}), "--02-03"),
            // Apple's year for "no year".
            (json!({"year": 1604, "month": 2, "day": 29}), "--02-29"),
            (json!({"year": 1980}), "1980"),
            (json!({"year": 1980, "month": 2}), "1980-02"),
            (
                json!({"@type": "Timestamp", "utc": "1980-02-03T00:00:00Z"}),
                "1980-02-03",
            ),
            (json!({}), ""),
        ] {
            assert_eq!(show_birthday(&date), expected, "{date}");
        }
    }

    /// Text no reader sees is not passed on, and what is written holds
    /// none and no line break where there is one line.
    #[test]
    fn invisible_text_is_neither_shown_nor_written() {
        let mut card = stored();
        card["name"]["full"] = json!("Ada\u{200B}\u{E0041}");
        card["notes"]["k1"]["note"] = json!("a\u{202E}b\r\nc");
        let out = contact(&card);
        assert_eq!(out["name"], "Ada");
        assert_eq!(out["note"], "ab\nc");
        for bad in [
            "a\nb",
            "a\rb",
            "a\u{200B}",
            "\u{202E}a",
            "a\u{2028}b",
            &"x".repeat(151),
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
                    phones: Some(vec![phone("1", Some(bad))]),
                    ..Default::default()
                },
                Fields {
                    phones: Some(vec![phone(&format!("1{bad}"), None)]),
                    ..Default::default()
                },
            ] {
                invalid(&stored(), fields);
            }
        }
        for bad in ["a\rb", "a\u{200B}", &"x".repeat(NOTE_CHARS + 1)] {
            invalid(
                &stored(),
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
        for fields in [
            Fields {
                emails: Some(vec![email("kestrel", None)]),
                ..Default::default()
            },
            Fields {
                emails: Some(vec![email("kestrel @x", None)]),
                ..Default::default()
            },
            Fields {
                phones: Some(vec![phone("kestrel", None)]),
                ..Default::default()
            },
            Fields {
                birthday: some("kestrel"),
                ..Default::default()
            },
            Fields {
                birthday: some("1980-02-30"),
                ..Default::default()
            },
            Fields {
                birthday: some("1980-2-3"),
                ..Default::default()
            },
            Fields {
                emails: Some((0..21).map(|i| email(&format!("k{i}@x"), None)).collect()),
                ..Default::default()
            },
        ] {
            let message = invalid(&stored(), fields);
            assert!(!message.contains("kestrel"), "{message}");
        }
    }

    /// Giving back what was read changes nothing.
    #[test]
    fn what_was_read_is_no_change() {
        let card = stored();
        let shown = contact(&card);
        let text = |field: &str| shown[field].as_str().map(str::to_string);
        let list = |field: &str| shown[field].clone();
        let fields = Fields {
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
        };
        assert_eq!(patched(&card, fields), json!({}));
        assert_eq!(patched(&card, Fields::default()), json!({}));
    }

    /// Of a list only the entries that change are named, and an entry that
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
            ]),
            ..Default::default()
        };
        assert_eq!(
            patched(&stored(), fields),
            json!({
                "emails/n1": {"address": "new@example.org", "contexts": {"work": true}},
                "emails/k2": null,
                "phones/k1": {
                    "number": "0170 1234567", "pref": 1,
                    "contexts": {"work": true}, "features": {"mobile": true, "voice": true}
                },
                "phones/k2": {"number": "+49 30 555", "label": "Yacht"},
            })
        );
        let none = Fields {
            emails: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(
            patched(&stored(), none),
            json!({"emails/k1": null, "emails/k2": null})
        );
    }

    /// A new id is none the card has, and an id is escaped in a path.
    #[test]
    fn ids_of_entries_are_safe_to_use() {
        let card = json!({
            "name": {"full": "A B"},
            "emails": {"n1": {"address": "a@example.org"}, "x/y~z": {"address": "b@example.org"}}
        });
        let fields = Fields {
            emails: Some(vec![
                email("a@example.org", None),
                email("c@example.org", None),
            ]),
            ..Default::default()
        };
        assert_eq!(
            patched(&card, fields),
            json!({"emails/n2": {"address": "c@example.org"}, "emails/x~1y~0z": null})
        );
    }

    /// A list that is not shown in full is not replaced by what was.
    #[test]
    fn a_list_too_long_to_show_is_not_replaced() {
        let many: Map<String, Value> = (0..21)
            .map(|i| {
                (
                    format!("k{i}"),
                    json!({"address": format!("a{i}@example.org")}),
                )
            })
            .collect();
        let mut card = stored();
        card["emails"] = json!(many);
        assert!(other_fields(&card).contains(&"emails".to_string()));
        let fields = Fields {
            emails: Some(vec![]),
            ..Default::default()
        };
        assert!(matches!(
            patch(&card, &fields),
            Err(ToolError::Refused {
                reason: "too_many_entries",
                ..
            })
        ));
    }

    #[test]
    fn labels_are_read_as_they_are_written() {
        for (text, property, expected) in [
            ("home", "emails", json!({"contexts": {"private": true}})),
            ("Work", "emails", json!({"contexts": {"work": true}})),
            // A mobile email address is the user's own label.
            ("mobile", "emails", json!({"label": "mobile"})),
            ("mobile", "phones", json!({"features": {"mobile": true}})),
            (
                "home fax",
                "phones",
                json!({"contexts": {"private": true}, "features": {"fax": true}}),
            ),
            ("work boat", "phones", json!({"label": "work boat"})),
            ("", "phones", json!({})),
        ] {
            let mut entry = json!({"label": "old", "contexts": {"private": true}});
            set_label(&mut entry, text, property);
            assert_eq!(entry, expected, "{text:?}");
            assert_eq!(label(&entry), if text == "Work" { "work" } else { text });
        }
    }

    /// The written-out name follows its parts; the parts the tools do not
    /// set stay.
    #[test]
    fn a_new_surname_changes_the_whole_name() {
        let fields = Fields {
            surname: some("Byron"),
            ..Default::default()
        };
        assert_eq!(
            patched(&stored(), fields),
            json!({"name": {
                "components": [
                    {"kind": "surname", "value": "Byron"},
                    {"kind": "given", "value": "Ada"},
                    {"kind": "given2", "value": "King"},
                    {"kind": "title", "value": "Dr."}
                ],
                "full": "Dr. Ada King Byron"
            }})
        );
        // A name whose own order counts (family name first) keeps it.
        let card = json!({"name": {
            "components": [{"kind": "surname", "value": "Wu"}, {"kind": "given", "value": "Li"}],
            "isOrdered": true, "full": "Wu Li"
        }});
        let fields = Fields {
            given_name: some("Mei"),
            ..Default::default()
        };
        assert_eq!(patched(&card, fields)["name"]["full"], "Wu Mei");
    }

    #[test]
    fn a_name_that_is_not_split_needs_both_parts() {
        let card = json!({"name": {"full": "Ada Lovelace"}});
        let surname = || Fields {
            surname: some("Byron"),
            ..Default::default()
        };
        invalid(&card, surname());
        let both = Fields {
            given_name: some("Ada"),
            ..surname()
        };
        assert_eq!(patched(&card, both)["name"]["full"], "Ada Byron");
        // Other fields do not ask for it.
        let note = Fields {
            note: some("x"),
            organization: some("O"),
            ..Default::default()
        };
        let out = patched(&card, note);
        assert!(out.get("name").is_none(), "{out}");
    }

    /// A contact without a name of its own is called by its organisation,
    /// also when that changes.
    #[test]
    fn an_organisation_is_a_name() {
        let of = |name: &str| Fields {
            organization: some(name),
            ..Default::default()
        };
        let new = patched(&Value::Null, of("Engines Ltd"));
        assert_eq!(
            new,
            json!({"name": {"full": "Engines Ltd"}, "organizations": {"n1": {"name": "Engines Ltd"}}})
        );
        assert_eq!(
            patched(&new, of("Looms Ltd")),
            json!({"name": {"full": "Looms Ltd"}, "organizations/n1": {"name": "Looms Ltd"}})
        );
        invalid(&new, of(""));
        // With a name of its own only the organisation changes, and its
        // department stays.
        assert_eq!(
            patched(&stored(), of("Looms Ltd")),
            json!({"organizations/k1": {"name": "Looms Ltd", "units": [{"name": "Analysis"}]}})
        );
    }

    #[test]
    fn a_contact_needs_a_name_only_when_the_name_is_changed() {
        invalid(&Value::Null, Fields::default());
        invalid(
            &Value::Null,
            Fields {
                given_name: some(" "),
                note: some("x"),
                ..Default::default()
            },
        );
        let nameless = json!({"emails": {"k1": {"address": "a@example.org"}}});
        assert_eq!(display_name(&nameless), "a@example.org");
        let note = Fields {
            note: some("x"),
            ..Default::default()
        };
        assert_eq!(
            patched(&nameless, note),
            json!({"notes": {"n1": {"note": "x"}}})
        );
    }

    #[test]
    fn single_fields_change_and_go() {
        let fields = Fields {
            job_title: some("Countess"),
            birthday: some("--12-10"),
            note: some("Short"),
            department: some(""),
            ..Default::default()
        };
        assert_eq!(
            patched(&stored(), fields),
            json!({
                "organizations/k1": {"name": "Engines Ltd"},
                "titles/k1": {"name": "Countess", "kind": "title"},
                "anniversaries/k1": {
                    "kind": "birth", "date": {"@type": "PartialDate", "month": 12, "day": 10}
                },
                "notes/k1": {"note": "Short"},
            })
        );
        let fields = Fields {
            job_title: some(""),
            birthday: some(""),
            note: some(""),
            ..Default::default()
        };
        assert_eq!(
            patched(&stored(), fields),
            json!({"titles/k1": null, "anniversaries/k1": null, "notes/k1": null})
        );
    }

    #[test]
    fn any_change_gives_another_etag() {
        let card = stored();
        assert_eq!(etag(&card), etag(&card.clone()));
        // The order of the fields says nothing.
        let mut sorted = card.clone();
        sorted.sort_all_objects();
        assert_eq!(etag(&card), etag(&sorted));
        // What the tools do not show counts too.
        for path in [
            "/media/k1/blobId",
            "/addresses/k1/timeZone",
            "/notes/k1/note",
        ] {
            let mut other = card.clone();
            *other.pointer_mut(path).unwrap() = json!("other");
            assert_ne!(etag(&card), etag(&other), "{path}");
        }
    }

    #[test]
    fn a_search_finds_words_in_part_and_numbers_in_any_notation() {
        let found = Found::of(&stored());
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
            "card",
            "birth",
            "+1 999 5551234",
        ] {
            assert!(!found.matches(text), "{text:?}");
        }
        assert_eq!(
            found.entry,
            json!({
                "id": "b", "name": "Dr. Ada King Lovelace", "organization": "Engines Ltd",
                "job_title": "Programmer",
                "email_addresses": ["ada@example.org", "ada@engines.example"],
                "phones": ["0170 1234567", "+49 30 555"],
            })
        );
    }

    /// The largest contact there can be fits a result, every character of
    /// it a quote that takes two; and so does a page of search entries.
    #[test]
    fn the_largest_contact_fits_a_result() {
        let long = "\"".repeat(NOTE_CHARS * 2);
        let many = |entry: Value| -> Value {
            let all: Map<String, Value> =
                (0..50).map(|i| (format!("k{i}"), entry.clone())).collect();
            json!(all)
        };
        let parts: Vec<Value> = ["name", "locality", "region", "postcode", "country"]
            .iter()
            .map(|kind| json!({"kind": kind, "value": long}))
            .collect();
        let mut card = json!({
            "id": "x".repeat(255),
            "name": {"full": long, "components": [
                {"kind": "given", "value": long}, {"kind": "surname", "value": long}
            ]},
            "nicknames": many(json!({"name": long})),
            "organizations": many(json!({"name": long, "units": [{"name": long}]})),
            "titles": many(json!({"name": long})),
            "emails": many(json!({"address": long, "label": long})),
            "phones": many(json!({"number": long, "label": long})),
            "addresses": many(json!({"components": parts, "label": long})),
            "notes": many(json!({"note": long})),
            "links": many(json!({"uri": long})),
        });
        for i in 0..50 {
            card[format!("{i}{long}")] = json!(1);
        }
        let out = contact(&card);
        assert_eq!(out["note_truncated"], true);
        let chars = out.to_string().chars().count();
        // And the content warning before it.
        assert!(chars + 200 < crate::tools::RESULT_BUDGET_CHARS, "{chars}");
        let entry = Found::of(&card).entry.to_string().len();
        assert!(entry < 10_000, "{entry}");
    }
}
