//! The contacts tools through an MCP client against stalwart-mcp and a live
//! Stalwart container. What a phone does is done over CardDAV, with the
//! account's own password.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use support::server::{
    McpClient, TestServer, captured_logs, client, fails, ok, spawn, unset_fields,
};
use support::stalwart::{
    CONTACTS_READ_PERMISSIONS, CONTACTS_WRITE_PERMISSIONS, Creds, MAIL_READ_PERMISSIONS,
    TestStalwart, shared,
};

/// An app password with the permissions for contacts and nothing else.
async fn password(s: &TestStalwart) -> &'static str {
    static PASSWORD: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let create = || s.create_app_password(CONTACTS_WRITE_PERMISSIONS);
    PASSWORD.get_or_init(create).await
}

async fn connect_with(extra_toml: &str) -> (&'static TestStalwart, TestServer, McpClient) {
    let s = shared().await;
    let server = spawn(s.http_base.as_str(), &s.user, password(s).await, extra_toml).await;
    let c = client(&server, &server.contacts_key).await;
    (s, server, c)
}

async fn connect() -> (&'static TestStalwart, TestServer, McpClient) {
    connect_with("").await
}

fn card_path(name: &str) -> String {
    format!("/dav/card/alice%40example.com/default/{name}.vcf")
}

/// Stores a vCard as a phone does.
async fn phone_writes(s: &TestStalwart, name: &str, lines: &[&str]) {
    let text = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{name}\r\n{}\r\nEND:VCARD\r\n",
        lines.join("\r\n")
    );
    let headers = [("Content-Type", "text/vcard")];
    let path = card_path(name);
    let (status, body, _) = s
        .raw(Creds::Account, "PUT", &path, Some(&text), &headers)
        .await;
    assert!(matches!(status, 201 | 204), "{status}: {body}");
}

/// The vCard as a phone reads it (version 3.0), its folded lines joined.
/// Stalwart 1.3 names the charset of a line that is not ASCII, 1.4 does not.
async fn phone_reads(s: &TestStalwart, name: &str) -> String {
    let headers = [("Accept", "text/vcard; version=3.0")];
    let (status, text, _) = s
        .raw(Creds::Account, "GET", &card_path(name), None, &headers)
        .await;
    assert_eq!(status, 200);
    text.replace("\r\n ", "").replace(";CHARSET=UTF-8", "")
}

/// The lines a phone reads that were not there before, and those that are
/// gone.
fn differences(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let not_in = |a: &str, b: &str| -> Vec<String> {
        let there: Vec<&str> = b.split("\r\n").collect();
        let lines = a.split("\r\n").filter(|l| !l.starts_with("REV:"));
        lines
            .filter(|l| !there.contains(l))
            .map(str::to_string)
            .collect()
    };
    (not_in(after, before), not_in(before, after))
}

/// The one contact a search for `text` finds, in full.
async fn found(c: &McpClient, text: &str) -> Value {
    let out = ok(c, "search_contacts", json!({"text": text})).await;
    assert_eq!(out["total"], 1, "{text}: {out}");
    let id = &out["contacts"][0]["id"];
    ok(c, "get_contact", json!({"id": id})).await
}

/// The arguments of a change to `contact`, with these fields.
fn change(contact: &Value, fields: Value) -> Value {
    let mut args = fields;
    args["id"] = contact["id"].clone();
    args["etag"] = contact["etag"].clone();
    args
}

#[tokio::test]
async fn a_new_contact_is_stored_and_found_at_once() {
    let (_s, _server, c) = connect().await;
    let fields = json!({
        "given_name": "Grace", "surname": "Hopperton",
        "organization": "Compilers Inc", "department": "Research", "job_title": "Admiral",
        "email_addresses": [
            {"address": "grace@compilers.example", "label": "work"},
            {"address": "gh@example.org", "label": "Boat"}
        ],
        "phones": [{"number": "+49 170 5550001", "label": "work mobile"}, {"number": "030 5550002"}],
        "addresses": [{
            "street": "Harbour Road 7\nFloor 2", "postcode": "20457", "city": "Hamburg",
            "country": "Germany", "label": "home"
        }],
        "birthday": "1906-12-09",
        "note": "Found a moth.\nKeeps it; in a book, \\ taped"
    });
    let new = ok(&c, "create_contact", fields.clone()).await;
    assert!(new.as_object().unwrap().keys().next().unwrap() == "content_warning");
    assert_eq!(new["name"], "Grace Hopperton");
    for (field, value) in fields.as_object().unwrap() {
        assert_eq!(&new[field], value, "{field}");
    }
    assert!(new.get("other_fields").is_none(), "{new}");
    assert_eq!(unset_fields(&new), [""; 0]);

    // Stalwart's own search would not have it yet.
    for text in [
        "hopperton",
        "Grace compilers",
        "0170/5550001",
        "hambu",
        "moth",
    ] {
        assert_eq!(found(&c, text).await, new, "{text}");
    }
    let none = ok(&c, "search_contacts", json!({"text": "nobody-here"})).await;
    assert_eq!((&none["total"], &none["contacts"]), (&json!(0), &json!([])));
}

#[tokio::test]
async fn a_contact_needs_something_to_be_called() {
    let (_s, _server, c) = connect().await;
    for args in [json!({}), json!({"given_name": " "}), json!({"note": "x"})] {
        let out = fails(&c, "create_contact", args).await;
        assert_eq!(out["error"], "invalid_argument", "{out}");
    }
    let shop = ok(&c, "create_contact", json!({"organization": "Corner Shop"})).await;
    assert_eq!(
        (&shop["name"], &shop["organization"]),
        (&json!("Corner Shop"), &json!("Corner Shop"))
    );
}

/// A phone's contact, changed in several places: the phone reads every
/// other line as before, what the tools do not show and labels of the
/// user's own among them.
#[tokio::test]
async fn a_change_keeps_everything_else() {
    let (s, _server, c) = connect().await;
    let photo = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    phone_writes(
        s,
        "keeps",
        &[
            "N:Kestrelmann;Jörg;Karl;Dr.;",
            "FN:Kestrelmann\\, Jörg (Baths)",
            "NICKNAME:Jogi",
            "item5.ORG:Baths AG;Sales",
            "item5.X-ABLabel:Since May",
            "item6.TITLE:Keeper",
            "item6.X-ABLabel:Deputy",
            "ROLE:Swimmer",
            "EMAIL;type=INTERNET;type=HOME;type=pref:joerg@example.org",
            "item1.EMAIL;type=INTERNET:jk@baths.example",
            "item1.X-ABLabel:Ferry",
            "TEL;type=CELL;type=VOICE;type=pref:0170 7770001",
            "item2.TEL:12345",
            "item2.X-ABLabel:Boat",
            "item3.ADR;type=HOME:;;Main Street 5;Berlin;;10115;Germany",
            "item3.X-ABADR:de",
            "BDAY;X-APPLE-OMIT-YEAR=1604;value=date:1604-04-01",
            "item4.X-ABDATE:2001-05-06",
            "item4.X-ABLabel:_$!<Anniversary>!$_",
            "NOTE:Likes ducks",
            "X-SOCIALPROFILE;type=twitter:https://x.example/jogi",
            "X-PRIVATE-THING:keep me",
            "GENDER:M",
            "REV:2026-01-02T03:04:05Z",
            &format!("PHOTO;ENCODING=b;TYPE=PNG:{photo}"),
        ],
    )
    .await;
    let before_card = phone_reads(s, "keeps").await;
    let before = found(&c, "kestrelmann").await;
    assert_eq!(before["birthday"], "--04-01");
    assert_eq!(
        before["other_fields"],
        json!([
            "role",
            "x-abdate",
            "x-socialprofile",
            "x-private-thing",
            "gender",
            "photo"
        ])
    );
    let fields = json!({
        "surname": "Kestrel",
        "phones": [
            {"number": "0170 7770001"}, {"number": "12345", "label": "work"},
            {"number": "030 777", "label": "Hut"}
        ]
    });
    let after = ok(&c, "update_contact", change(&before, fields)).await;
    assert_ne!(after["etag"], before["etag"]);
    let mut expected = before.clone();
    expected["name"] = json!("Kestrel, Jörg (Baths)");
    expected["surname"] = json!("Kestrel");
    expected["etag"] = after["etag"].clone();
    expected["phones"] = json!([
        {"number": "0170 7770001", "label": "mobile"},
        {"number": "12345", "label": "work"},
        {"number": "030 777", "label": "Hut"}
    ]);
    assert_eq!(after, expected);

    let after_card = phone_reads(s, "keeps").await;
    assert!(after_card.contains(photo), "{after_card}");
    let (new, gone) = differences(&before_card, &after_card);
    assert_eq!(
        new,
        [
            "N:Kestrel;Jörg;Karl;Dr.;",
            "FN:Kestrel\\, Jörg (Baths)",
            "item2.TEL;TYPE=WORK:12345",
            "item7.X-ABLabel:Hut",
            "item7.TEL:030 777",
        ]
    );
    assert_eq!(
        gone,
        [
            "N:Kestrelmann;Jörg;Karl;Dr.;",
            "FN:Kestrelmann\\, Jörg (Baths)",
            "item2.TEL:12345",
            "item2.X-ABLabel:Boat",
        ]
    );
    assert!(!after_card.contains("REV:20260102"), "{after_card}");

    // Everything given back as it was read is no change: no request changes
    // the contact, and its etag stays good.
    let mut same = after.clone();
    let fields = same.as_object_mut().unwrap();
    for shown_only in [
        "content_warning",
        "name",
        "prefix",
        "middle_name",
        "nicknames",
        "other_fields",
    ] {
        fields.remove(shown_only);
    }
    assert_eq!(ok(&c, "update_contact", same).await, after);
}

/// A group is a contact to a phone's address book and not to the tools.
#[tokio::test]
async fn a_group_is_shown_and_not_changed() {
    let (s, _server, c) = connect().await;
    let lines = [
        "N:Waders;;;;",
        "FN:Waders",
        "X-ADDRESSBOOKSERVER-KIND:group",
        "X-ADDRESSBOOKSERVER-MEMBER:urn:uuid:keeps",
    ];
    phone_writes(s, "waders", &lines).await;
    let group = found(&c, "waders").await;
    assert_eq!(group["kind"], "group");
    for (tool, fields) in [
        ("update_contact", json!({"note": "x"})),
        ("delete_contact", json!({})),
    ] {
        let out = fails(&c, tool, change(&group, fields)).await;
        assert_eq!(out["reason"], "contact_group", "{out}");
    }
    assert_eq!(found(&c, "waders").await, group);
}

/// Fields and lists that are emptied are gone for a phone as well.
#[tokio::test]
async fn a_change_removes_what_it_empties() {
    let (s, _server, c) = connect().await;
    phone_writes(
        s,
        "empties",
        &[
            "N:Wren;Ann;;;",
            "FN:Ann Wren",
            "ORG:Nests",
            "TITLE:Builder",
            "EMAIL;type=HOME:ann@example.org",
            "TEL;type=CELL:0170 7770002",
            "ADR;type=HOME:;;Lane 1;Bonn;;53111;Germany",
            "BDAY;value=date:1980-02-03",
            "NOTE:Sings",
        ],
    )
    .await;
    let before = found(&c, "ann wren").await;
    let fields = json!({
        "given_name": "", "organization": "", "job_title": "", "email_addresses": [], "phones": [],
        "addresses": [], "birthday": "", "note": ""
    });
    let after = ok(&c, "update_contact", change(&before, fields)).await;
    let left: Vec<&String> = after.as_object().unwrap().keys().collect();
    assert_eq!(
        left,
        ["content_warning", "id", "etag", "name", "surname"],
        "{after}"
    );
    let card = phone_reads(s, "empties").await;
    for gone in [
        "Ann", "Nests", "Builder", "ann@", "7770002", "Lane", "1980", "Sings",
    ] {
        assert!(!card.contains(gone), "{gone} is still there:\n{card}");
    }
    // Without its last name it would be called nothing.
    let out = fails(&c, "update_contact", change(&after, json!({"surname": ""}))).await;
    assert_eq!(out["error"], "invalid_argument");
}

/// A contact that changed since it was read is neither changed nor
/// deleted, whoever changed it. Another contact's change is no conflict.
#[tokio::test]
async fn a_change_needs_the_etag_of_the_contact_as_it_is() {
    let (s, _server, c) = connect().await;
    let named = |tel: &'static str| ["N:Heron;Gus;;;", "FN:Gus Heron", tel];
    phone_writes(s, "etag", &named("TEL:0170 7770003")).await;
    let read = found(&c, "gus heron").await;
    phone_writes(s, "etag", &named("TEL:0170 7770004")).await;
    for etag in [read["etag"].as_str().unwrap(), "x", " "] {
        let expected = if etag == " " {
            "invalid_argument"
        } else {
            "conflict"
        };
        let args = json!({"id": read["id"], "etag": etag});
        let out = fails(&c, "delete_contact", args.clone()).await;
        assert_eq!(out["error"], expected, "{out}");
        let mut args = args;
        args["note"] = json!("late");
        let out = fails(&c, "update_contact", args).await;
        assert_eq!(out["error"], expected, "{out}");
    }
    let now = found(&c, "gus heron").await;
    assert_eq!(now["phones"], json!([{"number": "0170 7770004"}]));
    assert!(now.get("note").is_none(), "{now}");

    ok(
        &c,
        "create_contact",
        json!({"given_name": "Someone", "surname": "Else"}),
    )
    .await;
    let after = ok(
        &c,
        "update_contact",
        change(&now, json!({"note": "in time"})),
    )
    .await;
    // The same call again: the etag is spent.
    let out = fails(&c, "update_contact", change(&now, json!({"note": "again"}))).await;
    assert_eq!(out["error"], "conflict");
    // Nothing to do is no change, and the etag stays good.
    let same = ok(
        &c,
        "update_contact",
        change(&after, json!({"note": "in time"})),
    )
    .await;
    assert_eq!(same, after);

    let gone = ok(&c, "delete_contact", change(&after, json!({}))).await;
    assert_eq!(gone, json!({"id": after["id"], "deleted": true}));
    for (tool, args) in [
        ("delete_contact", change(&after, json!({}))),
        ("update_contact", change(&after, json!({"note": "x"}))),
        ("get_contact", json!({"id": after["id"]})),
    ] {
        assert_eq!(fails(&c, tool, args).await["error"], "not_found", "{tool}");
    }
    let (status, _, _) = s
        .raw(Creds::Account, "GET", &card_path("etag"), None, &[])
        .await;
    assert_eq!(status, 404, "it is gone for the phone too");
}

/// The server keeps nothing about a contact between calls: what one server
/// read, another that has never seen the contact changes and deletes, and
/// a stale etag is stale for it too.
#[tokio::test]
async fn another_server_goes_on_where_one_left_off() {
    let (_s, _first, c) = connect().await;
    let args = json!({"given_name": "State", "surname": "Less"});
    let made = ok(&c, "create_contact", args).await;
    let (_s, _second, c) = connect().await;
    let after = ok(&c, "update_contact", change(&made, json!({"note": "x"}))).await;
    let (_s, _third, c) = connect().await;
    let out = fails(&c, "delete_contact", change(&made, json!({}))).await;
    assert_eq!(out["error"], "conflict");
    ok(&c, "delete_contact", change(&after, json!({}))).await;
}

/// Of two changes based on the same read, one is made and one refused.
#[tokio::test]
async fn two_changes_at_once_are_not_both_made() {
    let (_s, _server, c) = connect().await;
    let mut read = ok(
        &c,
        "create_contact",
        json!({"given_name": "Race", "surname": "Swift"}),
    )
    .await;
    for round in 0..10 {
        let change = |who: &str| change(&read, json!({"note": format!("{who} {round}")}));
        let (a, b) = tokio::join!(
            support::server::call(&c, "update_contact", change("a")),
            support::server::call(&c, "update_contact", change("b")),
        );
        let (won, lost) = if a.0 { (b, a) } else { (a, b) };
        assert!(!won.0 && lost.0, "round {round}: {won:?} {lost:?}");
        assert_eq!(lost.1["error"], "conflict");
        read = ok(&c, "get_contact", json!({"id": read["id"]})).await;
        assert_eq!(read, won.1);
    }
}

/// A phone and a tool change the same contact at the same moment: what
/// either was told is stored, is stored.
#[tokio::test]
async fn a_change_never_undoes_one_from_a_phone() {
    let (s, _server, c) = connect().await;
    let (mut tool_won, mut phone_won) = (0, 0);
    for round in 0..30 {
        let body = |tel: &str| {
            format!(
                "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:both\r\nFN:Both Terns\r\nTEL:{tel}\r\nEND:VCARD\r\n"
            )
        };
        phone_writes(s, "both", &["FN:Both Terns", "TEL:1"]).await;
        let read = found(&c, "both terns").await;
        let (_, _, etag) = s
            .raw(Creds::Account, "GET", &card_path("both"), None, &[])
            .await;
        let etag = etag.expect("etag");
        let (path, text) = (card_path("both"), body(&format!("2{round}")));
        let headers = [("Content-Type", "text/vcard"), ("If-Match", etag.as_str())];
        let list = json!({"phones": [{"number": "1"}, {"number": format!("3{round}")}]});
        let (tool, phone) = tokio::join!(
            support::server::call(&c, "update_contact", change(&read, list)),
            async {
                // Later in every round: before, between and after the tool's
                // own requests.
                tokio::time::sleep(std::time::Duration::from_micros(round * 80)).await;
                s.raw(Creds::Account, "PUT", &path, Some(&text), &headers)
                    .await
            },
        );
        let card = phone_reads(s, "both").await;
        if !tool.0 {
            tool_won += 1;
            assert!(
                card.contains(&format!("3{round}\r\n")),
                "round {round}:\n{card}"
            );
        } else {
            assert_eq!(tool.1["error"], "conflict", "round {round}: {}", tool.1);
        }
        if matches!(phone.0, 200 | 204) {
            phone_won += 1;
            assert!(
                card.contains(&format!("2{round}\r\n")),
                "round {round}:\n{card}"
            );
        }
    }
    eprintln!("30 rounds: the tool changed it {tool_won} times, the phone {phone_won} times");
}

/// More contacts than Stalwart returns at once: all are searched, in the
/// order of their names, page by page.
#[tokio::test]
async fn every_contact_is_searched() {
    let (s, _server, c) = connect().await;
    let book = s
        .jmap(
            Creds::Account,
            json!({
                "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"],
                "methodCalls": [["AddressBook/get", {"accountId": s.account_id()}, "0"]]
            }),
        )
        .await;
    let book = book.1["methodResponses"][0][1]["list"][0]["id"].clone();
    let book = book.as_str().unwrap();
    for batch in 0..2 {
        let create: serde_json::Map<String, Value> = (0..300)
            .map(|i| {
                let n = 999 - (batch * 300 + i);
                let card = json!({
                    "@type": "Card", "version": "1.0", "addressBookIds": {book: true},
                    "name": {"full": format!("Flock {n:03}")}
                });
                (format!("c{i}"), card)
            })
            .collect();
        let (_, out) = s
            .jmap(
                Creds::Account,
                json!({
                    "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"],
                    "methodCalls": [["ContactCard/set",
                        {"accountId": s.account_id(), "create": create}, "0"]]
                }),
            )
            .await;
        let created = out["methodResponses"][0][1]["created"].as_object();
        assert_eq!(created.map(|c| c.len()), Some(300), "{out}");
    }
    let page = |offset: u32, limit: u32| json!({"text": "flock", "offset": offset, "limit": limit});
    let names = |out: &Value| -> Vec<String> {
        let contacts = out["contacts"].as_array().unwrap();
        contacts
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    };
    let first = ok(&c, "search_contacts", page(0, 2)).await;
    assert_eq!(first["total"], 600);
    assert_eq!(first["truncated"], true);
    assert_eq!(names(&first), ["Flock 400", "Flock 401"]);
    assert!(first.get("incomplete").is_none(), "{first}");
    let last = ok(&c, "search_contacts", page(599, 2)).await;
    assert_eq!(last["truncated"], false);
    assert_eq!(names(&last), ["Flock 999"]);
    let past = ok(&c, "search_contacts", page(9999, 2)).await;
    assert_eq!(
        (&past["contacts"], &past["truncated"]),
        (&json!([]), &json!(false))
    );
    for limit in [0, 101] {
        let out = fails(&c, "search_contacts", page(0, limit)).await;
        assert_eq!(out["error"], "invalid_argument");
    }
}

/// Changes and deletions take from the key's daily counts; one that is
/// refused gives its count back.
#[tokio::test]
async fn changes_and_deletions_are_counted() {
    let (_s, _server, c) =
        connect_with("limits = { writes_per_day = 2, deletes_per_day = 1 }").await;
    let a = ok(
        &c,
        "create_contact",
        json!({"given_name": "Count", "surname": "One"}),
    )
    .await;
    let stale = json!({"id": a["id"], "etag": "stale", "note": "x"});
    assert_eq!(
        fails(&c, "update_contact", stale.clone()).await["error"],
        "conflict"
    );
    let a = ok(&c, "update_contact", change(&a, json!({"note": "x"}))).await;
    let out = fails(&c, "create_contact", json!({"given_name": "Two"})).await;
    assert_eq!(out["reason"], "limit_reached", "{out}");
    let stale = json!({"id": a["id"], "etag": "stale"});
    assert_eq!(
        fails(&c, "delete_contact", stale).await["error"],
        "conflict"
    );
    ok(&c, "delete_contact", change(&a, json!({}))).await;
    let out = fails(&c, "delete_contact", change(&a, json!({}))).await;
    assert_eq!(out["reason"], "limit_reached", "{out}");
}

/// The app password's permissions are a second fence: with those for
/// reading nothing is changed, and with those for mail no contact is read.
/// Neither stops the server from calling Stalwart.
#[tokio::test]
async fn the_app_password_limits_what_the_tools_can_do() {
    let (s, _server, writer) = connect().await;
    let made = ok(
        &writer,
        "create_contact",
        json!({"given_name": "Fence", "surname": "Post"}),
    )
    .await;

    let read_only = s.create_app_password(CONTACTS_READ_PERMISSIONS).await;
    let server = spawn(s.http_base.as_str(), &s.user, &read_only, "").await;
    let c = client(&server, &server.contacts_key).await;
    assert_eq!(found(&c, "fence post").await, made);
    for (tool, args) in [
        (
            "create_contact",
            json!({"given_name": "Fence", "surname": "Two"}),
        ),
        ("update_contact", change(&made, json!({"note": "x"}))),
        ("delete_contact", change(&made, json!({}))),
    ] {
        let out = fails(&c, tool, args).await;
        assert_eq!(out["error"], "upstream_error", "{tool}: {out}");
        assert_eq!(out["message"], "Stalwart refused this change");
    }
    assert_eq!(found(&c, "fence").await, made, "and reading goes on");
    let mail = client(&server, &server.mail_only_key).await;
    let out = fails(&mail, "list_mailboxes", json!({})).await;
    assert_eq!(out["error"], "upstream_error");

    // Without the permission for contacts the tools say so, call after
    // call, and everything else goes on: that is no rejected login.
    let mail_only = s.create_app_password(MAIL_READ_PERMISSIONS).await;
    let server = spawn(s.http_base.as_str(), &s.user, &mail_only, "").await;
    let c = client(&server, &server.contacts_key).await;
    let mail = client(&server, &server.mail_only_key).await;
    for _ in 0..3 {
        let out = fails(&c, "search_contacts", json!({})).await;
        assert_eq!(out["error"], "upstream_error");
        assert!(
            out["message"].as_str().unwrap().contains("permission"),
            "{out}"
        );
        ok(&mail, "list_mailboxes", json!({})).await;
    }
}

/// Nothing of a contact is logged: no argument and nothing that was read.
#[tokio::test]
async fn contacts_never_reach_the_log() {
    let (_s, _server, c) = connect().await;
    let made = ok(
        &c,
        "create_contact",
        json!({
            "given_name": "plover-marker", "organization": "dotterel-marker",
            "email_addresses": [{"address": "whimbrel-marker@example.com", "label": "stint-marker"}],
            "note": "phalarope-marker"
        }),
    )
    .await;
    ok(&c, "search_contacts", json!({"text": "plover-marker"})).await;
    ok(
        &c,
        "update_contact",
        change(&made, json!({"job_title": "godwit-marker"})),
    )
    .await;
    fails(
        &c,
        "update_contact",
        change(&made, json!({"birthday": "ruff-marker"})),
    )
    .await;
    fails(&c, "get_contact", json!({"id": "crake-marker/x"})).await;
    let logs = captured_logs();
    assert!(logs.contains("update_contact"));
    assert!(!logs.contains("-marker"), "a value is in the log");
}

/// A stand-in for Stalwart whose one address book answers a search with
/// `search`, and every other request to it with `status` and `body`. Also
/// counts the requests it gets.
async fn stand_in(
    search: &'static str,
    status: u16,
    body: &'static str,
) -> (String, Arc<AtomicUsize>) {
    use axum::http::{Method, StatusCode, Uri};
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move {
        let found = |path: &str, prop: &str| {
            format!(
                r#"<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:response><D:href>{path}</D:href><D:propstat><D:prop>{prop}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#
            )
        };
        let answer = match (method.as_str(), uri.path()) {
            ("PROPFIND", "/.well-known/carddav") => {
                found("/", "<D:current-user-principal><D:href>/p/</D:href></D:current-user-principal>")
            }
            ("PROPFIND", "/p/") => {
                found("/p/", "<C:addressbook-home-set><D:href>/h/</D:href></C:addressbook-home-set>")
            }
            ("PROPFIND", "/h/") => {
                found("/h/default/", "<D:resourcetype><C:addressbook/></D:resourcetype>")
            }
            ("REPORT", "/h/default/") => search.to_string(),
            _ => return (StatusCode::from_u16(status).unwrap(), body.to_string()),
        };
        (StatusCode::MULTI_STATUS, answer)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, requests)
}

/// The contact changes between the tool's own read and its request to
/// change or delete it: Stalwart is told the etag and refuses.
#[tokio::test]
async fn stalwart_is_asked_for_the_etag_with_the_change_itself() {
    use axum::http::{HeaderMap, Method, StatusCode};
    let (discovery, _) = stand_in("", 500, "").await;
    let app = axum::Router::new().fallback(
        move |method: Method, uri: axum::http::Uri, headers: HeaderMap| {
            let url = format!("{discovery}{}", uri.path());
            async move {
                let etag = [("etag", "\"1\"")];
                match method.as_str() {
                    "PROPFIND" => {
                        let answer = reqwest::Client::new().request(method, url).send().await;
                        let answer = answer.unwrap().text().await.unwrap();
                        (StatusCode::MULTI_STATUS, etag, answer)
                    }
                    "GET" => {
                        let card = "BEGIN:VCARD\r\nFN:Ann\r\nEND:VCARD\r\n";
                        (StatusCode::OK, etag, card.to_string())
                    }
                    _ if headers.get("if-match").is_some_and(|v| v == "\"1\"") => {
                        (StatusCode::PRECONDITION_FAILED, etag, String::new())
                    }
                    _ => (StatusCode::NO_CONTENT, etag, String::new()),
                }
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let server = spawn(&url, "alice@example.com", "unused", "").await;
    let c = client(&server, &server.contacts_key).await;
    let read = ok(&c, "get_contact", json!({"id": "default/a"})).await;
    for (tool, fields) in [
        ("update_contact", json!({"note": "x"})),
        ("delete_contact", json!({})),
    ] {
        let out = fails(&c, tool, change(&read, fields)).await;
        assert_eq!(out["error"], "conflict", "{tool}: {out}");
    }
}

/// An address book is no contact, and neither is anything outside the
/// contacts of the account.
#[tokio::test]
async fn only_a_contact_has_an_id() {
    let (_s, _server, c) = connect().await;
    for id in ["default", "default/", "", "../cal/default/x", "default/x/y"] {
        for (tool, args) in [
            ("get_contact", json!({"id": id})),
            (
                "update_contact",
                json!({"id": id, "etag": "1", "note": "x"}),
            ),
            ("delete_contact", json!({"id": id, "etag": "1"})),
        ] {
            let out = fails(&c, tool, args).await;
            assert_eq!(out["error"], "invalid_argument", "{tool} {id:?}: {out}");
        }
    }
}

/// Where Stalwart returns only part of the contacts, or one under a name
/// that makes no id, a search returns the others and says so. That is not
/// what asks for another page.
#[tokio::test]
async fn a_search_that_is_not_complete_says_so() {
    const CUT: &str = r#"<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:response><D:href>/h/default/a.vcf</D:href><D:propstat><D:prop><D:getetag>"1"</D:getetag><C:address-data>BEGIN:VCARD
FN:Ann
END:VCARD
</C:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:response><D:href>/h/default/</D:href><D:status>HTTP/1.1 507 Insufficient Storage</D:status></D:response></D:multistatus>"#;
    const ODD: &str = r#"<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:response><D:href>/h/default/a.vcf</D:href><D:propstat><D:prop><C:address-data>BEGIN:VCARD
FN:Ann
END:VCARD
</C:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:response><D:href>/h/default/a%2Fb.vcf</D:href><D:propstat><D:prop><C:address-data>BEGIN:VCARD
FN:Bob
END:VCARD
</C:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
    for answer in [CUT, ODD] {
        let (url, _) = stand_in(answer, 500, "").await;
        let server = spawn(&url, "alice@example.com", "unused", "").await;
        let c = client(&server, &server.contacts_key).await;
        let out = ok(&c, "search_contacts", json!({"text": "bob"})).await;
        assert_eq!(
            (&out["incomplete"], &out["truncated"], &out["total"]),
            (&json!(true), &json!(false), &json!(0))
        );
        let out = ok(&c, "search_contacts", json!({})).await;
        assert_eq!(out["contacts"], json!([{"id": "default/a", "name": "Ann"}]));
    }
}

/// A 403 that says something is a rejected login, which counts toward
/// Stalwart's ban: after it nothing is sent, by the mail tools either. One
/// without a word is a missing permission, and stops nothing.
#[tokio::test]
async fn a_rejected_login_stops_every_tool() {
    let problem = r#"{"type":"about:blank","status":403,"title":"Forbidden"}"#;
    for (body, rejected) in [(problem, true), ("", false)] {
        let (url, requests) = stand_in("", 403, body).await;
        let server = spawn(&url, "alice@example.com", "unused", "").await;
        let c = client(&server, &server.contacts_key).await;
        let out = fails(&c, "get_contact", json!({"id": "default/a"})).await;
        assert!(
            out["message"].as_str().unwrap().contains("app password"),
            "{out}"
        );
        let before = requests.load(Ordering::SeqCst);
        let mail = client(&server, &server.mail_only_key).await;
        fails(&c, "get_contact", json!({"id": "default/a"})).await;
        fails(&mail, "list_mailboxes", json!({})).await;
        let sent = requests.load(Ordering::SeqCst) - before;
        assert_eq!(sent == 0, rejected, "{body:?}: {sent} more requests");
    }
}
