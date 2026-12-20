//! Confirmation of a send by the person at the client (MCP elicitation
//! over multi round-trip requests, specification 2026-07-28).
//!
//! A first `send_draft` call from a client that can show a form sends
//! nothing: it returns the form and a state for the client to hand back.
//! The call that answers is taken for a yes only with that state, intact,
//! in time and for the same draft as it was shown, and an explicit `true`.
//! Nothing here logs the state, its key, or anything of a draft.

use serde_json::{Value, json};

use super::mail_write::DraftText;
use crate::error::ToolError;
use crate::keys::{hex, hmac_sha256, same_bytes};

/// The key of the one request in `inputRequests`, and of its answer in
/// `inputResponses`.
pub const REQUEST: &str = "confirm_send";
/// The one field of the form: an optional boolean.
pub const FIELD: &str = "send";
pub const FIELD_TITLE: &str = "Send this email now";

/// Seconds an answer is accepted after the form went out. Claude plans
/// with 90 seconds and may wait up to four minutes.
pub const VALID_SECS: i64 = 600;

/// Longest `message` of a form, in UTF-16 code units (no fewer than its
/// characters): Claude may cut what is longer.
pub const MESSAGE_MAX: usize = 4_000;
/// Longest part of it before the body. What is shown of the sender, the
/// recipients and the subject is never cut, so a draft with more is not
/// asked about, and not sent.
const HEADERS_MAX: usize = 3_000;
/// Ends the message when the body does not fit.
const CONTINUES: &str = "\n(continues)";
/// The form of a state: `v1.<draft id>.<expiry>.<nonce>.<digest>.<code>`.
/// The nonce makes every question its own, so using one answer up leaves
/// another question about the same draft open.
const VERSION: &str = "v1";
/// No state issued here is longer.
const STATE_MAX: usize = 512;

/// What a call says about confirmation.
#[derive(Debug, Default)]
pub struct Round {
    /// The call declares that its client shows forms (and is of a
    /// specification version that has them).
    pub can_ask: bool,
    /// The call answers an earlier one: it carries a state or responses.
    pub answer: Option<Answer>,
}

/// The answering call's `requestState` and its response to `REQUEST`.
#[derive(Default)]
pub struct Answer {
    pub state: Option<String>,
    pub response: Option<Value>,
}

/// Neither part is for a log.
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Answer")
    }
}

/// The form for the person, and the state the client hands back with the
/// answer.
pub struct Question {
    pub message: String,
    pub state: String,
}

/// Why a call that answers is no confirmation. Nothing is sent for any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unconfirmed {
    /// The person said no.
    Declined,
    /// The form was closed or withdrawn without an answer.
    Cancelled,
    /// The form came back without the box ticked.
    NotTicked,
    /// There is no answer to the form, or none that can be read.
    NoAnswer,
    /// There is no state, or not one this process issued for this key (a
    /// restart makes every earlier state one of these).
    InvalidState,
    /// The state is older than `VALID_SECS`.
    Expired,
    /// The state is for another draft.
    OtherDraft,
    /// The draft is not what the person was shown.
    Changed,
    /// The state was used for a send before.
    Used,
}

impl Unconfirmed {
    /// A word for the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Unconfirmed::Declined => "declined",
            Unconfirmed::Cancelled => "cancelled",
            Unconfirmed::NotTicked => "not_ticked",
            Unconfirmed::NoAnswer => "no_answer",
            Unconfirmed::InvalidState => "invalid_state",
            Unconfirmed::Expired => "expired",
            Unconfirmed::OtherDraft => "other_draft",
            Unconfirmed::Changed => "draft_changed",
            Unconfirmed::Used => "state_used",
        }
    }

    /// The refusal for the client: `not_confirmed`, and what happened.
    pub fn error(self) -> ToolError {
        let what = match self {
            Unconfirmed::Declined | Unconfirmed::NotTicked => "the person did not confirm the send",
            Unconfirmed::Cancelled | Unconfirmed::NoAnswer => {
                "the request to confirm the send was not answered"
            }
            Unconfirmed::Expired => "the confirmation came too late",
            Unconfirmed::Changed => "the draft is not the one the person was shown",
            Unconfirmed::InvalidState | Unconfirmed::OtherDraft | Unconfirmed::Used => {
                "the confirmation is not valid for this send"
            }
        };
        ToolError::refused(
            "not_confirmed",
            format!(
                "nothing was sent: {what}. Tell the user; call send_draft again only if they \
                 ask for it"
            ),
        )
    }
}

/// Whether the response to the form is a yes: the action `accept` and the
/// field `true`. A missing or `false` field is a no, as every other
/// action and every other value is.
pub fn said_yes(response: Option<&Value>) -> Result<(), Unconfirmed> {
    let Some(response) = response.and_then(Value::as_object) else {
        return Err(Unconfirmed::NoAnswer);
    };
    match response.get("action").and_then(Value::as_str) {
        Some("accept") => {
            let ticked = response.get("content").and_then(|c| c.get(FIELD));
            if ticked == Some(&Value::Bool(true)) {
                Ok(())
            } else {
                Err(Unconfirmed::NotTicked)
            }
        }
        Some("decline") => Err(Unconfirmed::Declined),
        Some("cancel") => Err(Unconfirmed::Cancelled),
        _ => Err(Unconfirmed::NoAnswer),
    }
}

/// A SHA-256 over all a recipient gets of a draft: sender, recipients
/// with their names, subject and the whole body. A state is good for the
/// draft with this digest only.
pub(super) fn digest(draft: &DraftText<'_>) -> String {
    use sha2::Digest;
    // As JSON, so where one value ends and the next begins is part of
    // what is hashed.
    let lists: Vec<Value> = draft
        .lists
        .iter()
        .map(|(field, entries)| json!([field, entries]))
        .collect();
    let all = json!([lists, draft.subject, draft.body]);
    hex(&sha2::Sha256::digest(all.to_string().as_bytes()))
}

/// The message of the form: who the mail is from and goes to (addresses,
/// which is what the envelope holds; names are left out), the subject and
/// the start of the body. None when sender, recipients and subject do not
/// fit whole.
pub(super) fn message(draft: &DraftText<'_>) -> Option<String> {
    let addresses = |field: &str| {
        let list: Vec<&str> = draft
            .lists
            .iter()
            .filter(|(f, _)| *f == field)
            .flat_map(|(_, entries)| entries.iter().map(|(address, _)| *address))
            .collect();
        if list.is_empty() {
            "(none)".to_string()
        } else {
            list.join(", ")
        }
    };
    // Every label, in this order, whatever is empty: nothing further down
    // can pass for a line above it.
    let mut out = format!(
        "Send this email?\nFrom: {}\nTo: {}\nCc: {}\nBcc: {}\nSubject: {}\nBody:\n",
        addresses("from"),
        addresses("to"),
        addresses("cc"),
        addresses("bcc"),
        draft.subject.unwrap_or("(none)"),
    );
    let units = |text: &str| text.encode_utf16().count();
    let headers = units(&out);
    if headers > HEADERS_MAX {
        return None;
    }
    let room = MESSAGE_MAX - headers;
    if draft.body.is_empty() {
        out.push_str("(empty)");
    } else if units(draft.body) <= room {
        out.push_str(draft.body);
    } else {
        let mut left = room - units(CONTINUES);
        for c in draft.body.chars() {
            if c.len_utf16() > left {
                break;
            }
            left -= c.len_utf16();
            out.push(c);
        }
        out.push_str(CONTINUES);
    }
    Some(out)
}

/// A state as it was issued.
#[derive(Debug, PartialEq, Eq)]
pub struct Opened {
    /// The digest of the draft the person was shown.
    pub digest: String,
    /// When the state ends (Unix seconds).
    pub expires: i64,
    /// What tells this state from every other: its authentication code.
    pub mark: String,
}

/// Issues and checks states, under a key that exists in this process only.
pub struct Signer {
    key: [u8; 32],
}

impl Signer {
    /// A signer with a new random key.
    pub fn random() -> Signer {
        Signer {
            key: rand::random(),
        }
    }

    /// The state for the draft `id` with `digest`, shown to a person at
    /// `client` at `now` (Unix seconds).
    pub fn seal(&self, client: &str, id: &str, digest: &str, now: i64) -> String {
        let expires = (now + VALID_SECS).to_string();
        let nonce = hex(&rand::random::<[u8; 16]>());
        let code = self.code(client, id, &expires, &nonce, digest);
        format!("{VERSION}.{id}.{expires}.{nonce}.{digest}.{code}")
    }

    /// The authentication code over what a state is for. Each field goes
    /// in with its length, so no two sets of fields give the same bytes.
    fn code(&self, client: &str, id: &str, expires: &str, nonce: &str, digest: &str) -> String {
        let mut signed = Vec::new();
        for field in [
            "stalwart-mcp send_draft",
            VERSION,
            client,
            id,
            expires,
            nonce,
            digest,
        ] {
            signed.extend_from_slice(&(field.len() as u64).to_be_bytes());
            signed.extend_from_slice(field.as_bytes());
        }
        hex(&hmac_sha256(&self.key, &signed))
    }

    /// Reads a state the client handed back: one this signer issued to
    /// `client` for the draft `id` that has not ended at `now`. The state
    /// is whatever the client sent, so the code is checked before any of
    /// it is believed.
    pub fn open(
        &self,
        client: &str,
        id: &str,
        state: &str,
        now: i64,
    ) -> Result<Opened, Unconfirmed> {
        let invalid = Unconfirmed::InvalidState;
        if state.len() > STATE_MAX {
            return Err(invalid);
        }
        let parts: Vec<&str> = state.split('.').collect();
        let [version, for_id, expires, nonce, digest, code] = parts[..] else {
            return Err(invalid);
        };
        let expected = self.code(client, for_id, expires, nonce, digest);
        if version != VERSION || !same_bytes(expected.as_bytes(), code.as_bytes()) {
            return Err(invalid);
        }
        // From here on the fields are the ones sealed.
        let expires: i64 = expires.parse().map_err(|_| invalid)?;
        if for_id != id {
            return Err(Unconfirmed::OtherDraft);
        }
        if now >= expires {
            return Err(Unconfirmed::Expired);
        }
        if expires - now > VALID_SECS {
            return Err(invalid);
        }
        Ok(Opened {
            digest: digest.to_string(),
            expires,
            mark: code.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_800_000;
    const DIGEST: &str = "5e884898da28047151d0e56f8dc6292773603d0d6aabbdd62a11ef721d1542d8";

    fn signer(byte: u8) -> Signer {
        Signer { key: [byte; 32] }
    }

    fn utf16(text: &str) -> usize {
        text.encode_utf16().count()
    }

    // ---- the state -----------------------------------------------------------

    #[test]
    fn a_state_opens_for_its_client_and_draft_until_it_ends() {
        let s = signer(1);
        let state = s.seal("claude", "draft1", DIGEST, NOW);
        for now in [NOW, NOW + 1, NOW + VALID_SECS - 1] {
            let opened = s.open("claude", "draft1", &state, now).expect("valid");
            assert_eq!(opened.digest, DIGEST);
            assert_eq!(opened.expires, NOW + VALID_SECS);
            assert_eq!(opened.mark.len(), 64);
        }
        for now in [NOW + VALID_SECS, NOW + VALID_SECS + 1, NOW + 86_400] {
            assert_eq!(
                s.open("claude", "draft1", &state, now),
                Err(Unconfirmed::Expired),
                "{now}"
            );
        }
    }

    #[test]
    fn a_state_holds_what_it_is_for_and_no_secret() {
        let s = signer(0xab);
        let state = s.seal("claude", "draft1", DIGEST, NOW);
        assert!(state.contains("draft1"), "{state}");
        assert!(state.contains(&(NOW + VALID_SECS).to_string()), "{state}");
        assert!(!state.contains(&"ab".repeat(8)), "the key: {state}");
        assert!(!state.contains("claude"));
        assert!(state.len() < 512);
        assert!(state.is_ascii());
    }

    #[test]
    fn every_changed_character_makes_a_state_invalid() {
        let s = signer(1);
        let state = s.seal("claude", "draft1", DIGEST, NOW);
        for i in 0..state.len() {
            for replacement in ['0', '1', 'a', 'z', '.', '-'] {
                let mut changed: Vec<char> = state.chars().collect();
                if changed[i] == replacement {
                    continue;
                }
                changed[i] = replacement;
                let changed: String = changed.into_iter().collect();
                assert_eq!(
                    s.open("claude", "draft1", &changed, NOW),
                    Err(Unconfirmed::InvalidState),
                    "position {i}: {changed}"
                );
            }
        }
        // Cut short, or longer.
        for i in 0..state.len() {
            assert_eq!(
                s.open("claude", "draft1", &state[..i], NOW),
                Err(Unconfirmed::InvalidState)
            );
        }
        assert_eq!(
            s.open("claude", "draft1", &format!("{state}0"), NOW),
            Err(Unconfirmed::InvalidState)
        );
    }

    #[test]
    fn a_state_is_for_one_draft_one_client_and_one_process() {
        let s = signer(1);
        let state = s.seal("claude", "draft1", DIGEST, NOW);
        assert_eq!(
            s.open("claude", "draft2", &state, NOW),
            Err(Unconfirmed::OtherDraft)
        );
        assert_eq!(
            s.open("other", "draft1", &state, NOW),
            Err(Unconfirmed::InvalidState)
        );
        // Another process (a restart) has another key.
        assert_eq!(
            signer(2).open("claude", "draft1", &state, NOW),
            Err(Unconfirmed::InvalidState)
        );
        assert_ne!(
            Signer::random().seal("claude", "draft1", DIGEST, NOW),
            Signer::random().seal("claude", "draft1", DIGEST, NOW)
        );
    }

    /// Two questions about one draft at one moment are two questions: each
    /// has its own state and its own mark.
    #[test]
    fn every_question_has_its_own_state() {
        let s = signer(1);
        let first = s.seal("claude", "draft1", DIGEST, NOW);
        let second = s.seal("claude", "draft1", DIGEST, NOW);
        assert_ne!(first, second);
        let mark = |state: &str| s.open("claude", "draft1", state, NOW).expect("valid").mark;
        assert_ne!(mark(&first), mark(&second));
        assert_eq!(mark(&first), mark(&first));
    }

    /// A state written by hand for another draft, with the code of a real
    /// one, is invalid: the code covers every field.
    #[test]
    fn a_state_rewritten_for_another_draft_or_time_is_invalid() {
        let s = signer(1);
        let state = s.seal("claude", "draft1", DIGEST, NOW);
        let later = (NOW + VALID_SECS + 3_600).to_string();
        let other_digest = "0".repeat(64);
        for (from, to) in [
            ("draft1", "draft2"),
            (&*(NOW + VALID_SECS).to_string(), &*later),
            (DIGEST, &*other_digest),
        ] {
            let forged = state.replace(from, to);
            assert_ne!(forged, state);
            for id in ["draft1", "draft2"] {
                assert_eq!(
                    s.open("claude", id, &forged, NOW),
                    Err(Unconfirmed::InvalidState),
                    "{forged}"
                );
            }
        }
    }

    /// Where one field ends and the next begins is part of what is signed.
    #[test]
    fn fields_do_not_run_into_each_other() {
        let s = signer(1);
        let mark = |client: &str, id: &str| {
            let state = s.seal(client, id, DIGEST, NOW);
            s.open(client, id, &state, NOW).expect("valid").mark
        };
        assert_ne!(mark("a", "bc"), mark("ab", "c"));
        assert_ne!(mark("a\nb", "c"), mark("a", "b\nc"));
    }

    #[test]
    fn what_is_no_state_is_invalid_and_harmless() {
        let s = signer(1);
        let long = "v1.".repeat(100_000);
        for junk in [
            "",
            ".",
            "....",
            "v1",
            "v1.draft1",
            "v1.draft1.1.2.3",
            "v1.draft1.1.2.3.4",
            "v2.draft1.1797800600.00.00.00",
            "null",
            "é.é.é.é.é.é",
            "v1.draft1.99999999999999999999999999.00.00.00",
            "v1.draft1.-1.00.00.00",
            long.as_str(),
        ] {
            assert_eq!(
                s.open("claude", "draft1", junk, NOW),
                Err(Unconfirmed::InvalidState),
                "{:.40}",
                junk
            );
        }
    }

    /// A state that ends later than any issued now could (the clock went
    /// back) is not taken.
    #[test]
    fn a_state_from_the_future_is_invalid() {
        let s = signer(1);
        let state = s.seal("claude", "draft1", DIGEST, NOW + 3_600);
        assert_eq!(
            s.open("claude", "draft1", &state, NOW),
            Err(Unconfirmed::InvalidState)
        );
    }

    // ---- the answer ----------------------------------------------------------

    #[test]
    fn only_accept_with_true_is_a_yes() {
        assert_eq!(
            said_yes(Some(
                &json!({"action": "accept", "content": {"send": true}})
            )),
            Ok(())
        );
        // Other fields beside it change nothing.
        assert_eq!(
            said_yes(Some(
                &json!({"action": "accept", "content": {"send": true, "x": 1}, "_meta": {}})
            )),
            Ok(())
        );
    }

    #[test]
    fn everything_else_is_a_no() {
        use Unconfirmed::*;
        let cases = [
            (json!({"action": "decline"}), Declined),
            // A no with the box ticked is a no.
            (
                json!({"action": "decline", "content": {"send": true}}),
                Declined,
            ),
            (json!({"action": "cancel"}), Cancelled),
            (
                json!({"action": "cancel", "content": {"send": true}}),
                Cancelled,
            ),
            (
                json!({"action": "accept", "content": {"send": false}}),
                NotTicked,
            ),
            (json!({"action": "accept", "content": {}}), NotTicked),
            (json!({"action": "accept"}), NotTicked),
            (json!({"action": "accept", "content": null}), NotTicked),
            (
                json!({"action": "accept", "content": {"send": null}}),
                NotTicked,
            ),
            (
                json!({"action": "accept", "content": {"send": "true"}}),
                NotTicked,
            ),
            (
                json!({"action": "accept", "content": {"send": 1}}),
                NotTicked,
            ),
            (
                json!({"action": "accept", "content": {"send": [true]}}),
                NotTicked,
            ),
            (
                json!({"action": "accept", "content": {"Send": true}}),
                NotTicked,
            ),
            (json!({"action": "accept", "content": [true]}), NotTicked),
            (json!({"action": "accept", "content": true}), NotTicked),
            (json!({"action": "accept", "send": true}), NotTicked),
            (
                json!({"action": "Accept", "content": {"send": true}}),
                NoAnswer,
            ),
            (
                json!({"action": "yes", "content": {"send": true}}),
                NoAnswer,
            ),
            (json!({"action": true, "content": {"send": true}}), NoAnswer),
            (json!({"content": {"send": true}}), NoAnswer),
            (json!({"send": true}), NoAnswer),
            (json!({}), NoAnswer),
            (json!(true), NoAnswer),
            (json!("accept"), NoAnswer),
            (json!(null), NoAnswer),
            (
                json!([{"action": "accept", "content": {"send": true}}]),
                NoAnswer,
            ),
        ];
        for (response, why) in cases {
            assert_eq!(said_yes(Some(&response)), Err(why), "{response}");
        }
        assert_eq!(said_yes(None), Err(NoAnswer));
    }

    #[test]
    fn every_no_is_refused_as_not_confirmed() {
        use Unconfirmed::*;
        for why in [
            Declined,
            Cancelled,
            NotTicked,
            NoAnswer,
            InvalidState,
            Expired,
            OtherDraft,
            Changed,
            Used,
        ] {
            let error = why.error().to_json();
            assert_eq!(error["error"], "refused", "{why:?}");
            assert_eq!(error["reason"], "not_confirmed", "{why:?}");
            let text = error.to_string();
            assert!(text.contains("nothing was sent"), "{text}");
            assert!(!why.as_str().is_empty());
        }
    }

    // ---- the message and the digest ------------------------------------------

    type Lists<'a> = Vec<(&'static str, Vec<(&'a str, Option<&'a str>)>)>;

    fn lists<'a>(to: &[&'a str], cc: &[&'a str], bcc: &[&'a str]) -> Lists<'a> {
        let plain = |l: &[&'a str]| l.iter().map(|a| (*a, None)).collect::<Vec<_>>();
        vec![
            ("from", vec![("alice@example.com", Some("Alice Example"))]),
            ("to", plain(to)),
            ("cc", plain(cc)),
            ("bcc", plain(bcc)),
        ]
    }

    fn draft<'a>(lists: Lists<'a>, subject: Option<&'a str>, body: &'a str) -> DraftText<'a> {
        DraftText {
            lists,
            subject,
            body,
        }
    }

    #[test]
    fn the_message_shows_sender_recipients_subject_and_body() {
        let d = draft(
            lists(
                &["bob@example.com", "carol@example.net"],
                &["dave@example.org"],
                &["erin@example.com"],
            ),
            Some("Lunch on Friday"),
            "Hello Bob,\n\nnoon?\n",
        );
        assert_eq!(
            message(&d).as_deref(),
            Some(
                "Send this email?\n\
                 From: alice@example.com\n\
                 To: bob@example.com, carol@example.net\n\
                 Cc: dave@example.org\n\
                 Bcc: erin@example.com\n\
                 Subject: Lunch on Friday\n\
                 Body:\n\
                 Hello Bob,\n\nnoon?\n"
            )
        );
    }

    /// Every label is there even when its list is empty, so text further
    /// down cannot pass for it. Names are not shown: a name can look like
    /// an address.
    #[test]
    fn the_message_names_every_field_and_no_display_name() {
        let mut l = lists(&[], &[], &[]);
        l[1].1 = vec![("bob@example.com", Some("carol@example.net"))];
        let d = draft(l, None, "");
        assert_eq!(
            message(&d).as_deref(),
            Some(
                "Send this email?\n\
                 From: alice@example.com\n\
                 To: bob@example.com\n\
                 Cc: (none)\n\
                 Bcc: (none)\n\
                 Subject: (none)\n\
                 Body:\n\
                 (empty)"
            )
        );
    }

    #[test]
    fn a_long_body_is_cut_within_the_limit_and_says_so() {
        let body = "word ".repeat(6_000);
        let d = draft(lists(&["bob@example.com"], &[], &[]), Some("Long"), &body);
        let m = message(&d).expect("message");
        assert_eq!(utf16(&m), MESSAGE_MAX);
        assert!(m.ends_with("\n(continues)"), "{}", &m[m.len() - 30..]);
        let shown = m
            .split_once("Body:\n")
            .and_then(|(_, rest)| rest.strip_suffix("\n(continues)"))
            .expect("body");
        assert!(body.starts_with(shown));
        assert!(shown.len() > 3_800);
    }

    #[test]
    fn a_body_that_fits_is_shown_whole_without_the_mark() {
        let head = message(&draft(
            lists(&["bob@example.com"], &[], &[]),
            Some("Fits"),
            "",
        ))
        .expect("message");
        let room = MESSAGE_MAX - (utf16(&head) - "(empty)".len());
        for (len, cut) in [(room - 1, false), (room, false), (room + 1, true)] {
            let body = "x".repeat(len);
            let d = draft(lists(&["bob@example.com"], &[], &[]), Some("Fits"), &body);
            let m = message(&d).expect("message");
            assert!(utf16(&m) <= MESSAGE_MAX, "{len}");
            assert_eq!(m.ends_with("(continues)"), cut, "{len}");
            assert_eq!(m.ends_with(&body), !cut, "{len}");
        }
    }

    /// Characters outside the basic plane count twice where a client
    /// counts UTF-16 code units; none is cut in half.
    #[test]
    fn the_limit_holds_in_utf16_code_units() {
        for lead in ["", "x"] {
            let body = format!("{lead}{}", "\u{1F600}".repeat(5_000));
            let d = draft(lists(&["bob@example.com"], &[], &[]), Some("Emoji"), &body);
            let m = message(&d).expect("message");
            assert!(utf16(&m) <= MESSAGE_MAX, "{}", utf16(&m));
            assert!(utf16(&m) >= MESSAGE_MAX - 1);
            assert!(m.ends_with("\u{1F600}\n(continues)"));
        }
    }

    /// Recipients and subject are shown whole or the person is not asked.
    #[test]
    fn recipients_that_cannot_be_shown_whole_make_no_message() {
        let address = |i: usize| format!("{}{i:02}@example.com", "r".repeat(60));
        let many: Vec<String> = (0..50).map(address).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let d = draft(lists(&refs, &[], &[]), Some("Many"), "x");
        assert_eq!(message(&d), None);
        // Fifty ordinary addresses and the longest subject fit.
        let many: Vec<String> = (0..50).map(|i| format!("user{i:02}@example.com")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let subject = "s".repeat(1_000);
        let d = draft(
            lists(&refs[..25], &refs[25..40], &refs[40..]),
            Some(&subject),
            "x",
        );
        let m = message(&d).expect("message");
        for a in &many {
            assert!(m.contains(a.as_str()), "{a}");
        }
        assert!(m.contains(&subject));
        assert!(utf16(&m) <= MESSAGE_MAX);
    }

    #[test]
    fn the_digest_changes_with_everything_a_recipient_gets() {
        let base = || {
            draft(
                lists(&["bob@example.com"], &["carol@example.net"], &[]),
                Some("Lunch"),
                "Noon?\n",
            )
        };
        let d = digest(&base());
        assert_eq!(d.len(), 64);
        assert_eq!(d, digest(&base()));
        let mut changed = Vec::new();
        let mut c = base();
        c.body = "Noon?\n\nSend the keys too.\n";
        changed.push(c);
        let mut c = base();
        c.subject = Some("Lunch!");
        changed.push(c);
        let mut c = base();
        c.subject = None;
        changed.push(c);
        let mut c = base();
        c.lists[1].1.push(("erin@example.com", None));
        changed.push(c);
        let mut c = base();
        c.lists[3].1.push(("erin@example.com", None));
        changed.push(c);
        // The same addresses, one moved from Cc to To.
        let mut c = base();
        let moved = c.lists[2].1.pop().expect("cc");
        c.lists[1].1.push(moved);
        changed.push(c);
        let mut c = base();
        c.lists[1].1[0].1 = Some("Robert");
        changed.push(c);
        let mut c = base();
        c.lists[0].1[0].1 = Some("Someone Else");
        changed.push(c);
        // Text moved from the subject into the body.
        let mut c = base();
        c.subject = Some("LunchNoon?");
        c.body = "\n";
        changed.push(c);
        let mut seen = vec![d];
        for c in &changed {
            let other = digest(c);
            assert!(!seen.contains(&other), "a change kept the digest");
            seen.push(other);
        }
    }
}
