//! Errors a tool returns to the client. Messages never contain Stalwart's
//! response bodies or credentials.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    InvalidId,
    InvalidArgument(String),
    NotFound,
    UpstreamAuth,
    /// The app password expired on this day, by the configuration: nothing
    /// is sent to Stalwart. To a client it is `upstream_auth` with the
    /// date.
    PasswordExpired(chrono::NaiveDate),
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
    /// Stalwart refused the change (HTTP 403 on a write).
    UpstreamForbidden,
    /// The item changed since the caller read it (etag mismatch, HTTP 412).
    Conflict,
    /// The server will not make this change; `reason` is stable for callers.
    Refused {
        reason: &'static str,
        hint: String,
    },
}

impl ToolError {
    pub fn code(&self) -> &'static str {
        match self {
            ToolError::InvalidId => "invalid_id",
            ToolError::InvalidArgument(_) => "invalid_argument",
            ToolError::NotFound => "not_found",
            ToolError::UpstreamAuth | ToolError::PasswordExpired(_) => "upstream_auth",
            ToolError::Upstream => "upstream_error",
            ToolError::UpstreamTooLarge => "upstream_error",
            ToolError::ReadOnlyKey => "read_only_key",
            ToolError::MailNotEnabled => "mail_not_enabled",
            ToolError::CalendarNotEnabled => "calendar_not_enabled",
            ToolError::TasksNotEnabled => "tasks_not_enabled",
            ToolError::UpstreamForbidden => "upstream_forbidden",
            ToolError::Conflict => "conflict",
            ToolError::Refused { .. } => "refused",
        }
    }

    pub fn message(&self) -> String {
        match self {
            ToolError::InvalidId => "the id is not valid for this account".into(),
            ToolError::InvalidArgument(m) => m.clone(),
            ToolError::NotFound => "no such item".into(),
            ToolError::UpstreamAuth => "Stalwart rejected the server's app password (wrong, \
                expired, or missing a permission this tool needs)"
                .into(),
            ToolError::PasswordExpired(date) => format!(
                "the server's Stalwart app password expired on {date} \
                 (stalwart.password_expires); nothing is sent to Stalwart until the \
                 server has a new password and a new date"
            ),
            ToolError::Upstream | ToolError::UpstreamTooLarge => {
                "Stalwart could not be reached or answered with an error".into()
            }
            ToolError::ReadOnlyKey => "this key is read-only; it cannot use write tools".into(),
            ToolError::MailNotEnabled => "this key has no access to mail".into(),
            ToolError::CalendarNotEnabled => "this key has no access to the calendar".into(),
            ToolError::TasksNotEnabled => "this key has no access to tasks".into(),
            ToolError::UpstreamForbidden => "Stalwart refused this change".into(),
            ToolError::Conflict => {
                "the item changed since you read it; read it again and retry with its new etag"
                    .into()
            }
            ToolError::Refused { hint, .. } => hint.clone(),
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
    fn every_error_has_its_code() {
        let expired = chrono::NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        for (error, code) in [
            (ToolError::InvalidId, "invalid_id"),
            (ToolError::invalid("x"), "invalid_argument"),
            (ToolError::NotFound, "not_found"),
            (ToolError::UpstreamAuth, "upstream_auth"),
            (ToolError::PasswordExpired(expired), "upstream_auth"),
            (ToolError::Upstream, "upstream_error"),
            (ToolError::UpstreamTooLarge, "upstream_error"),
            (ToolError::ReadOnlyKey, "read_only_key"),
            (ToolError::MailNotEnabled, "mail_not_enabled"),
            (ToolError::CalendarNotEnabled, "calendar_not_enabled"),
            (ToolError::TasksNotEnabled, "tasks_not_enabled"),
            (ToolError::UpstreamForbidden, "upstream_forbidden"),
            (ToolError::Conflict, "conflict"),
            (ToolError::refused("why", "hint"), "refused"),
        ] {
            let json = error.to_json();
            assert_eq!(json["error"], code, "{error:?}");
            assert!(json["message"].as_str().is_some_and(|m| !m.is_empty()));
        }
        // A refusal carries its reason, and no other error has one.
        assert_eq!(ToolError::refused("why", "hint").to_json()["reason"], "why");
        assert!(ToolError::NotFound.to_json().get("reason").is_none());
    }
}
