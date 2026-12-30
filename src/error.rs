//! Errors a tool returns to the client. Messages never contain Stalwart's
//! response bodies or credentials.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    InvalidId,
    InvalidArgument(String),
    NotFound,
    /// `NotFound` as a client gets it: the message says which argument
    /// names nothing and where to get one that does (`tools::IdArgument`).
    Missing(String),
    UpstreamAuth,
    Upstream,
    /// Stalwart's answer was larger than this server reads. To a client it
    /// is an upstream error like any other; inside, it tells a tool to ask
    /// again for less.
    UpstreamTooLarge,
    /// The client's key is read-only and the tool writes.
    ReadOnlyKey,
    /// The client's key was not given mail access and the tool reads mail.
    MailNotEnabled,
    /// The client's key has no calendar level and the tool or the item
    /// is about events.
    CalendarNotEnabled,
    /// The client's key has no tasks level and the tool or the item is
    /// about tasks.
    TasksNotEnabled,
    /// The client's key has no contacts level and the tool is about
    /// contacts.
    ContactsNotEnabled,
    /// Stalwart refused the change (HTTP 403 on a write).
    UpstreamForbidden,
    /// The item changed since the caller read it (etag mismatch, HTTP 412).
    Conflict,
    /// The server will not make this change; `reason` is stable for callers.
    Refused {
        reason: &'static str,
        hint: String,
    },
    /// The client went away before the call changed anything
    /// (`upstream::until_gone`). Only the log sees it.
    Cancelled,
}

impl ToolError {
    /// The code a client sees. Six of them: what the caller got wrong
    /// (`invalid_argument`), what is not there (`not_found`), what changed
    /// meanwhile (`conflict`), what the key may not do (`not_permitted`),
    /// what the server will not do (`refused`, with a reason), and what
    /// went wrong at Stalwart (`upstream_error`). The message says which
    /// case of a code it is. A seventh, `cancelled`, reaches only the log.
    pub fn code(&self) -> &'static str {
        match self {
            ToolError::InvalidId | ToolError::InvalidArgument(_) => "invalid_argument",
            ToolError::NotFound | ToolError::Missing(_) => "not_found",
            ToolError::Conflict => "conflict",
            ToolError::ReadOnlyKey
            | ToolError::MailNotEnabled
            | ToolError::CalendarNotEnabled
            | ToolError::TasksNotEnabled
            | ToolError::ContactsNotEnabled => "not_permitted",
            ToolError::Refused { .. } => "refused",
            ToolError::Cancelled => "cancelled",
            ToolError::Upstream
            | ToolError::UpstreamTooLarge
            | ToolError::UpstreamAuth
            | ToolError::UpstreamForbidden => "upstream_error",
        }
    }

    pub fn message(&self) -> String {
        match self {
            ToolError::InvalidId => "the id is not valid for this account".into(),
            ToolError::InvalidArgument(m) | ToolError::Missing(m) => m.clone(),
            ToolError::NotFound => "no such item".into(),
            ToolError::UpstreamAuth => "Stalwart rejected the server's app password (wrong, \
                expired, or missing a permission this tool needs)"
                .into(),
            ToolError::Upstream | ToolError::UpstreamTooLarge => {
                "Stalwart could not be reached or answered with an error".into()
            }
            ToolError::ReadOnlyKey => {
                "this key may read here and not change anything: it has no write level".into()
            }
            ToolError::MailNotEnabled => "this key has no access to mail".into(),
            ToolError::CalendarNotEnabled => "this key has no access to the calendar".into(),
            ToolError::TasksNotEnabled => "this key has no access to tasks".into(),
            ToolError::ContactsNotEnabled => "this key has no access to contacts".into(),
            ToolError::UpstreamForbidden => "Stalwart refused this change".into(),
            ToolError::Conflict => {
                "the item changed since you read it; read it again and retry with its new etag"
                    .into()
            }
            ToolError::Refused { hint, .. } => hint.clone(),
            ToolError::Cancelled => "the client closed the connection".into(),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut v = serde_json::json!({"error": self.code(), "message": self.message()});
        if let ToolError::Refused { reason, .. } = self {
            v["reason"] = serde_json::json!(reason);
        }
        v
    }

    pub fn invalid(message: impl Into<String>) -> ToolError {
        ToolError::InvalidArgument(message.into())
    }

    pub fn refused(reason: &'static str, hint: impl Into<String>) -> ToolError {
        ToolError::Refused {
            reason,
            hint: hint.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code a client sees for each error; callers match on these.
    #[test]
    fn every_error_has_one_of_six_codes() {
        let cases = [
            (ToolError::InvalidId, "invalid_argument", "id"),
            (ToolError::invalid("x"), "invalid_argument", "x"),
            (ToolError::NotFound, "not_found", "no such item"),
            (ToolError::Missing("x".into()), "not_found", "x"),
            (ToolError::Conflict, "conflict", "etag"),
            (ToolError::ReadOnlyKey, "not_permitted", "no write level"),
            (ToolError::MailNotEnabled, "not_permitted", "mail"),
            (ToolError::CalendarNotEnabled, "not_permitted", "calendar"),
            (ToolError::TasksNotEnabled, "not_permitted", "tasks"),
            (ToolError::ContactsNotEnabled, "not_permitted", "contacts"),
            (ToolError::refused("why", "hint"), "refused", "hint"),
            (
                ToolError::Upstream,
                "upstream_error",
                "could not be reached",
            ),
            (
                ToolError::UpstreamTooLarge,
                "upstream_error",
                "could not be reached",
            ),
            (ToolError::UpstreamAuth, "upstream_error", "app password"),
            (
                ToolError::UpstreamForbidden,
                "upstream_error",
                "refused this change",
            ),
        ];
        let mut codes = std::collections::BTreeSet::new();
        for (error, code, says) in cases {
            let json = error.to_json();
            assert_eq!(json["error"], code, "{error:?}");
            // The message tells the cases of one code apart.
            assert!(
                json["message"].as_str().is_some_and(|m| m.contains(says)),
                "{json}"
            );
            codes.insert(code);
        }
        assert_eq!(codes.len(), 6);
        // A refusal carries its reason, and no other error has one.
        assert_eq!(ToolError::refused("why", "hint").to_json()["reason"], "why");
        assert!(ToolError::NotFound.to_json().get("reason").is_none());
        // For the log alone: the client this would go to has gone.
        assert_eq!(ToolError::Cancelled.code(), "cancelled");
    }
}
