//! Configuration file (TOML). Secrets are read from files named in it.

use std::net::SocketAddr;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

/// A secret value; never printed.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Secret {
        Secret(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

#[derive(Debug, Clone)]
pub struct StalwartConfig {
    pub url: url::Url,
    pub username: String,
    pub password: Secret,
}

/// The shorthand `access` of a key: this level for the calendar and for
/// tasks, unless the key names a level for that side itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
}

/// What a client's key may do with one side, the calendar (events) or the
/// tasks: nothing, read, or read and write. Ordered: a higher level
/// includes the lower ones.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    None,
    Read,
    Write,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::None => "none",
            Level::Read => "read",
            Level::Write => "write",
        }
    }
}

impl From<Access> for Level {
    fn from(access: Access) -> Level {
        match access {
            Access::Read => Level::Read,
            Access::Write => Level::Write,
        }
    }
}

/// The calendar and tasks levels of a key: a level named for a side
/// counts; without one the shorthand `access` does; without either the
/// side is `none`.
pub fn resolve_levels(
    access: Option<Access>,
    calendar: Option<Level>,
    tasks: Option<Level>,
) -> (Level, Level) {
    let shorthand = access.map_or(Level::None, Level::from);
    (calendar.unwrap_or(shorthand), tasks.unwrap_or(shorthand))
}

/// Whether a key with these levels may do nothing at all.
pub fn grants_nothing(calendar: Level, tasks: Level, mail: MailAccess) -> bool {
    calendar == Level::None && tasks == Level::None && mail == MailAccess::None
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::Write => "write",
        }
    }
}

/// What a client's key may do with mail. The levels are not a ladder:
/// `Write` includes `Read`, but `Send` is limited to drafts and includes
/// neither (`tools::refusal` decides per tool).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum MailAccess {
    /// No mail tools.
    #[default]
    None,
    /// The read-only mail tools.
    Read,
    /// The read tools, plus drafts and organising mail.
    Write,
    /// Drafts only: read, delete and send them.
    Send,
}

impl MailAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            MailAccess::None => "none",
            MailAccess::Read => "read",
            MailAccess::Write => "write",
            MailAccess::Send => "send",
        }
    }
}

#[derive(Debug, Clone)]
pub struct KeyConfig {
    pub name: String,
    pub sha256: [u8; 32],
    /// Level for events.
    pub calendar: Level,
    /// Level for tasks.
    pub tasks: Level,
    pub mail: MailAccess,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub stalwart: StalwartConfig,
    pub keys: Vec<KeyConfig>,
    pub allowed_origins: Vec<String>,
    /// `Host` header values accepted (DNS rebinding protection): loopback
    /// names, the listen address, and the configured public host names.
    pub allowed_hosts: Vec<String>,
    pub default_timezone: chrono_tz::Tz,
    /// Collection (display name or id) new events go to when none is given.
    pub default_event_collection: Option<String>,
    /// Collection (display name or id) new tasks go to when none is given.
    pub default_task_collection: Option<String>,
    pub limits: Limits,
    pub mail: MailConfig,
    /// When the Stalwart app password expires, if the operator recorded it.
    pub password_expires: Option<chrono::NaiveDate>,
    warnings: Vec<String>,
}

/// Settings of the mail tools.
#[derive(Debug, Clone)]
pub struct MailConfig {
    /// Who `send_draft` may send to. `None`: not configured, nothing is
    /// sent.
    pub send_allowed_recipients: Option<Vec<AllowedRecipient>>,
    /// Messages `send_draft` sends per UTC day, all keys together.
    pub send_limit_per_day: u32,
}

/// One entry of `mail.send_allowed_recipients`, its ASCII letters in lower
/// case. Only ASCII case is folded when matching: Unicode lower-casing
/// would turn look-alikes (the Kelvin sign) into the letters they imitate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowedRecipient {
    /// `"*"`: any address.
    Anyone,
    /// `"*@domain"`: any address at exactly this domain.
    Domain(String),
    /// One address.
    Address(String),
}

impl AllowedRecipient {
    /// Reads an entry: `*`, `*@domain` or an address.
    fn parse(entry: &str) -> Option<AllowedRecipient> {
        let entry = entry.to_ascii_lowercase();
        if entry == "*" {
            return Some(AllowedRecipient::Anyone);
        }
        // Checked as an address with a stand-in for the star.
        let (address, domain_only) = match entry.strip_prefix("*@") {
            Some(domain) => (format!("x@{domain}"), true),
            None => (entry.clone(), false),
        };
        if address.contains('*') || !crate::text::is_address(&address) {
            return None;
        }
        Some(if domain_only {
            AllowedRecipient::Domain(entry[2..].to_string())
        } else {
            AllowedRecipient::Address(entry)
        })
    }
}

impl AllowedRecipient {
    /// Whether this entry allows sending to `address`.
    pub fn allows(&self, address: &str) -> bool {
        let address = address.to_ascii_lowercase();
        match self {
            AllowedRecipient::Anyone => true,
            AllowedRecipient::Address(allowed) => address == *allowed,
            // An address has one `@`; with more, nothing matches.
            AllowedRecipient::Domain(allowed) => {
                let mut parts = address.split('@');
                matches!(
                    (parts.next(), parts.next(), parts.next()),
                    (Some(_), Some(domain), None) if domain == allowed
                )
            }
        }
    }
}

pub const DEFAULT_SEND_LIMIT_PER_DAY: u32 = 20;
pub const MAX_SEND_LIMIT_PER_DAY: u32 = 1000;

#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawMail {
    /// Removed; accepted so that an old configuration still starts.
    authserv_id: Option<toml::Value>,
    send_allowed_recipients: Option<Vec<String>>,
    send_limit_per_day: Option<u32>,
}

/// Per-key limits and server timeouts.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Calls that change data without deleting it (create_event,
    /// update_event, create_task, update_task, create_draft, update_email)
    /// per key per UTC day.
    pub writes_per_day: u32,
    /// Deletions (delete_item, delete_draft, update_email into the trash
    /// or Junk) per key per UTC day.
    pub deletes_per_day: u32,
    /// Time a client has to send its request headers.
    pub header_timeout_secs: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            writes_per_day: 300,
            deletes_per_day: 50,
            header_timeout_secs: 10,
        }
    }
}

#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    /// Removed; accepted so that an old configuration still starts.
    calls_per_minute: Option<toml::Value>,
    writes_per_day: Option<u32>,
    deletes_per_day: Option<u32>,
    header_timeout_secs: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    listen: Option<SocketAddr>,
    default_timezone: String,
    #[serde(default)]
    allowed_origins: Vec<String>,
    #[serde(default)]
    allowed_hosts: Vec<String>,
    default_event_collection: Option<String>,
    default_task_collection: Option<String>,
    #[serde(default)]
    limits: RawLimits,
    #[serde(default)]
    mail: RawMail,
    stalwart: RawStalwart,
    #[serde(default)]
    keys: Vec<RawKey>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStalwart {
    url: url::Url,
    username: String,
    password_file: std::path::PathBuf,
    #[serde(default)]
    allow_insecure_http: bool,
    /// YYYY-MM-DD.
    password_expires: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKey {
    name: String,
    sha256: String,
    access: Option<Access>,
    calendar: Option<Level>,
    tasks: Option<Level>,
    #[serde(default)]
    mail: MailAccess,
}

fn invalid(msg: impl Into<String>) -> ConfigError {
    ConfigError::Invalid(msg.into())
}

fn parse_hash(name: &str, hex: &str) -> Result<[u8; 32], ConfigError> {
    let bad = || invalid(format!("key \"{name}\": sha256 must be 64 hex characters"));
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(bad());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
    }
    Ok(out)
}

impl Config {
    /// Reads and validates the file. `password_file` is relative to the
    /// directory of the configuration file unless absolute.
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let read = |p: &Path| {
            std::fs::read_to_string(p).map_err(|source| ConfigError::Read {
                path: p.display().to_string(),
                source,
            })
        };
        let raw: RawConfig =
            toml::from_str(&read(path)?).map_err(|e| invalid(e.message().to_string()))?;

        let url = raw.stalwart.url;
        match url.scheme() {
            "https" => {}
            "http" if raw.stalwart.allow_insecure_http => {}
            _ => {
                return Err(invalid(
                    "stalwart.url must use https (set allow_insecure_http = true only for tests)",
                ));
            }
        }

        let password_path = path
            .parent()
            .unwrap_or(Path::new("."))
            .join(&raw.stalwart.password_file);
        let mut warnings = Vec::new();
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&password_path)
                && meta.permissions().mode() & 0o077 != 0
            {
                warnings.push(format!(
                    "the app password file {} is readable by others (mode {:o}); chmod 600 it",
                    password_path.display(),
                    meta.permissions().mode() & 0o777
                ));
            }
        }
        for (key, set) in [
            (
                "limits.calls_per_minute",
                raw.limits.calls_per_minute.is_some(),
            ),
            ("mail.authserv_id", raw.mail.authserv_id.is_some()),
        ] {
            if set {
                warnings.push(format!(
                    "no longer used: {key} (remove it from the configuration)"
                ));
            }
        }
        let password_expires = raw
            .stalwart
            .password_expires
            .as_deref()
            .map(|d| {
                chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(|_| {
                    invalid(format!("stalwart.password_expires {d:?} is not YYYY-MM-DD"))
                })
            })
            .transpose()?;
        let defaults = Limits::default();
        let limits = Limits {
            writes_per_day: raw.limits.writes_per_day.unwrap_or(defaults.writes_per_day),
            deletes_per_day: raw
                .limits
                .deletes_per_day
                .unwrap_or(defaults.deletes_per_day),
            header_timeout_secs: raw
                .limits
                .header_timeout_secs
                .unwrap_or(defaults.header_timeout_secs),
        };
        if limits.writes_per_day == 0 || limits.writes_per_day > 100_000 {
            return Err(invalid("limits.writes_per_day is 1 to 100000"));
        }
        if limits.deletes_per_day > 100_000 {
            return Err(invalid("limits.deletes_per_day is 0 to 100000"));
        }
        if limits.header_timeout_secs == 0 || limits.header_timeout_secs > 300 {
            return Err(invalid("limits.header_timeout_secs is 1 to 300"));
        }
        let password = read(&password_path)?
            .trim_end_matches(['\r', '\n'])
            .to_string();
        if password.is_empty() {
            return Err(invalid("stalwart.password_file is empty"));
        }

        let default_timezone: chrono_tz::Tz = raw.default_timezone.parse().map_err(|_| {
            invalid(format!(
                "default_timezone \"{}\" is not an IANA time zone",
                raw.default_timezone
            ))
        })?;

        if raw.keys.is_empty() {
            return Err(invalid("at least one [[keys]] entry is required"));
        }
        let mut keys: Vec<KeyConfig> = Vec::with_capacity(raw.keys.len());
        for k in raw.keys {
            if k.name.is_empty() {
                return Err(invalid("key name must not be empty"));
            }
            if keys.iter().any(|existing| existing.name == k.name) {
                return Err(invalid(format!("duplicate key name \"{}\"", k.name)));
            }
            let sha256 = parse_hash(&k.name, &k.sha256)?;
            let (calendar, tasks) = resolve_levels(k.access, k.calendar, k.tasks);
            if grants_nothing(calendar, tasks, k.mail) {
                return Err(invalid(format!(
                    "key \"{}\" grants nothing: set access, calendar, tasks or mail",
                    k.name
                )));
            }
            keys.push(KeyConfig {
                name: k.name,
                sha256,
                calendar,
                tasks,
                mail: k.mail,
            });
        }

        let listen = raw
            .listen
            .unwrap_or(SocketAddr::from(([127, 0, 0, 1], 8080)));
        let port = listen.port();
        let mut allowed_hosts: Vec<String> = vec![
            "localhost".into(),
            "127.0.0.1".into(),
            "[::1]".into(),
            format!("localhost:{port}"),
            format!("127.0.0.1:{port}"),
            format!("[::1]:{port}"),
            listen.ip().to_string(),
            listen.to_string(),
        ];
        allowed_hosts.extend(raw.allowed_hosts);
        allowed_hosts.sort();
        allowed_hosts.dedup();

        let send_allowed_recipients = raw
            .mail
            .send_allowed_recipients
            .map(|entries| {
                if entries.is_empty() {
                    return Err(invalid(
                        "mail.send_allowed_recipients is empty: list who may be sent to, or \
                         leave it out to keep sending off",
                    ));
                }
                entries
                    .iter()
                    .enumerate()
                    .map(|(i, entry)| {
                        AllowedRecipient::parse(entry).ok_or_else(|| {
                            invalid(format!(
                                "mail.send_allowed_recipients entry {} is not an address, \
                                 \"*@domain\" or \"*\"",
                                i + 1
                            ))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        let send_limit_per_day = raw
            .mail
            .send_limit_per_day
            .unwrap_or(DEFAULT_SEND_LIMIT_PER_DAY);
        if !(1..=MAX_SEND_LIMIT_PER_DAY).contains(&send_limit_per_day) {
            return Err(invalid("mail.send_limit_per_day is 1 to 1000"));
        }

        Ok(Config {
            listen,
            stalwart: StalwartConfig {
                url,
                username: raw.stalwart.username,
                password: Secret::new(password),
            },
            keys,
            allowed_origins: raw.allowed_origins,
            allowed_hosts,
            default_timezone,
            default_event_collection: raw.default_event_collection,
            default_task_collection: raw.default_task_collection,
            limits,
            mail: MailConfig {
                send_allowed_recipients,
                send_limit_per_day,
            },
            password_expires,
            warnings,
        })
    }
}

impl Config {
    /// Problems found while loading that do not stop the server.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The day the app password expired, if `stalwart.password_expires`
    /// is before `today`. On the day itself it still counts as good.
    pub fn password_expired(&self, today: chrono::NaiveDate) -> Option<chrono::NaiveDate> {
        self.password_expires.filter(|expires| *expires < today)
    }

    /// A warning when the app password expires within 14 days or has expired.
    pub fn expiry_warning(&self, today: chrono::NaiveDate) -> Option<String> {
        let expires = self.password_expires?;
        let days = (expires - today).num_days();
        if self.password_expired(today).is_some() {
            Some(format!(
                "the Stalwart app password expired on {expires} (stalwart.password_expires): \
                 nothing is sent to Stalwart; create a new one, put its date in the \
                 configuration and restart"
            ))
        } else if days <= 14 {
            Some(format!(
                "the Stalwart app password expires on {expires} (in {days} days); rotate it"
            ))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn write(dir: &Path, toml: &str) -> std::path::PathBuf {
        std::fs::write(dir.join("app-password"), "s3cret-value\n").unwrap();
        let p = dir.join("config.toml");
        std::fs::write(&p, toml).unwrap();
        p
    }

    fn base(url: &str, extra_stalwart: &str, keys: &str, tz: &str) -> String {
        format!(
            "default_timezone = \"{tz}\"\n\
             [stalwart]\nurl = \"{url}\"\nusername = \"alice@example.com\"\n\
             password_file = \"app-password\"\n{extra_stalwart}\n{keys}"
        )
    }

    fn key(name: &str) -> String {
        format!("[[keys]]\nname = \"{name}\"\nsha256 = \"{HASH}\"\naccess = \"write\"\n")
    }

    fn load(toml: &str) -> Result<Config, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        Config::load(&write(dir.path(), toml))
    }

    #[test]
    fn minimal_config_loads_with_defaults() {
        let cfg = load(&base(
            "https://mail.example.com",
            "",
            &key("claude"),
            "Europe/Berlin",
        ))
        .unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(cfg.keys.len(), 1);
        assert_eq!(cfg.keys[0].sha256[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(cfg.default_timezone.name(), "Europe/Berlin");
        assert!(cfg.allowed_origins.is_empty());
    }

    #[test]
    fn rejects_http_without_flag() {
        let err = load(&base("http://127.0.0.1:8080", "", &key("c"), "UTC")).unwrap_err();
        assert!(err.to_string().contains("https"), "{err}");
    }

    #[test]
    fn accepts_http_with_flag() {
        let cfg = load(&base(
            "http://127.0.0.1:8080",
            "allow_insecure_http = true",
            &key("c"),
            "UTC",
        ));
        assert!(cfg.is_ok(), "{:?}", cfg.err());
    }

    #[test]
    fn rejects_unknown_timezone() {
        let err = load(&base(
            "https://mail.example.com",
            "",
            &key("c"),
            "Mars/Olympus",
        ))
        .unwrap_err();
        assert!(err.to_string().contains("Mars/Olympus"), "{err}");
    }

    #[test]
    fn reads_password_from_file_and_trims_newline() {
        let cfg = load(&base("https://mail.example.com", "", &key("c"), "UTC")).unwrap();
        assert_eq!(cfg.stalwart.password.expose(), "s3cret-value");
    }

    #[test]
    fn debug_does_not_print_password() {
        let cfg = load(&base("https://mail.example.com", "", &key("c"), "UTC")).unwrap();
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("s3cret-value"), "{dbg}");
    }

    #[test]
    fn rejects_duplicate_key_names() {
        let keys = format!("{}{}", key("same"), key("same"));
        let err = load(&base("https://mail.example.com", "", &keys, "UTC")).unwrap_err();
        assert!(err.to_string().contains("same"), "{err}");
    }

    #[test]
    fn rejects_empty_keys() {
        let err = load(&base("https://mail.example.com", "", "", "UTC")).unwrap_err();
        assert!(err.to_string().contains("keys"), "{err}");
    }

    #[test]
    fn rejects_malformed_hash() {
        let keys = "[[keys]]\nname = \"c\"\nsha256 = \"abc\"\naccess = \"read\"\n";
        assert!(load(&base("https://mail.example.com", "", keys, "UTC")).is_err());
    }

    #[test]
    fn rejects_unknown_fields() {
        let toml = format!(
            "{}\nsurprise = 1\n",
            base("https://mail.example.com", "", &key("c"), "UTC")
        );
        // `surprise` lands in the last table ([[keys]]), which must reject it.
        assert!(load(&toml).is_err());
    }
    #[test]
    fn allowed_hosts_default_to_loopback_and_listen() {
        let toml = format!(
            "listen = \"127.0.0.1:9000\"\n{}",
            base("https://mail.example.com", "", &key("c"), "UTC")
        );
        let cfg = load(&toml).unwrap();
        for h in ["localhost", "127.0.0.1", "127.0.0.1:9000", "localhost:9000"] {
            assert!(
                cfg.allowed_hosts.iter().any(|a| a == h),
                "{h} missing: {:?}",
                cfg.allowed_hosts
            );
        }
    }

    #[test]
    fn allowed_hosts_from_config_are_added() {
        let toml = format!(
            "allowed_hosts = [\"mcp.example.com\"]\n{}",
            base("https://mail.example.com", "", &key("c"), "UTC")
        );
        let cfg = load(&toml).unwrap();
        assert!(cfg.allowed_hosts.iter().any(|a| a == "mcp.example.com"));
        assert!(cfg.allowed_hosts.iter().any(|a| a == "localhost"));
    }
    #[test]
    fn unknown_mail_settings_are_rejected() {
        let unknown = format!(
            "mail.surprise = 1\n{}",
            base("https://mail.example.com", "", &key("c"), "UTC")
        );
        assert!(load(&unknown).is_err());
    }

    fn bare_key(levels: &str) -> String {
        base(
            "https://mail.example.com",
            "",
            &format!("[[keys]]\nname = \"c\"\nsha256 = \"{HASH}\"\n{levels}\n"),
            "UTC",
        )
    }

    fn levels_of(levels: &str) -> (Level, Level, MailAccess) {
        let cfg = load(&bare_key(levels)).unwrap_or_else(|e| panic!("{levels:?}: {e}"));
        (cfg.keys[0].calendar, cfg.keys[0].tasks, cfg.keys[0].mail)
    }

    #[test]
    fn access_sets_both_sides() {
        assert_eq!(
            levels_of("access = \"read\""),
            (Level::Read, Level::Read, MailAccess::None)
        );
        assert_eq!(
            levels_of("access = \"write\""),
            (Level::Write, Level::Write, MailAccess::None)
        );
    }

    #[test]
    fn explicit_level_overrides_access() {
        assert_eq!(
            levels_of("access = \"write\"\ntasks = \"read\""),
            (Level::Write, Level::Read, MailAccess::None)
        );
        assert_eq!(
            levels_of("access = \"read\"\ncalendar = \"write\""),
            (Level::Write, Level::Read, MailAccess::None)
        );
        // An explicit "none" takes a side away from the shorthand.
        assert_eq!(
            levels_of("access = \"write\"\ncalendar = \"none\""),
            (Level::None, Level::Write, MailAccess::None)
        );
    }

    #[test]
    fn absent_levels_are_none_without_access() {
        assert_eq!(
            levels_of("tasks = \"write\""),
            (Level::None, Level::Write, MailAccess::None)
        );
        assert_eq!(
            levels_of("calendar = \"read\""),
            (Level::Read, Level::None, MailAccess::None)
        );
    }

    #[test]
    fn key_granting_nothing_is_an_error() {
        for levels in [
            "",
            "mail = \"none\"",
            "calendar = \"none\"\ntasks = \"none\"",
            "calendar = \"none\"\ntasks = \"none\"\nmail = \"none\"",
            // The shorthand, taken away again on both sides.
            "access = \"write\"\ncalendar = \"none\"\ntasks = \"none\"",
        ] {
            let err = load(&bare_key(levels)).expect_err(levels).to_string();
            assert!(
                err.contains("key \"c\" grants nothing"),
                "{levels:?}: {err}"
            );
            // What to set is named, the shorthand included.
            assert!(err.contains("access"), "{levels:?}: {err}");
        }
    }

    #[test]
    fn mail_only_key_is_accepted() {
        for mail in [MailAccess::Read, MailAccess::Write, MailAccess::Send] {
            assert_eq!(
                levels_of(&format!("mail = \"{}\"", mail.as_str())),
                (Level::None, Level::None, mail)
            );
        }
    }

    #[test]
    fn unknown_level_is_rejected() {
        for levels in [
            "access = \"admin\"",
            "tasks = \"admin\"",
            "calendar = \"admin\"",
            // Mail's "send" is no calendar or tasks level.
            "tasks = \"send\"",
            "access = \"none\"",
            "access = \"read\"\ntasks = \"Write\"",
        ] {
            assert!(load(&bare_key(levels)).is_err(), "{levels:?}");
        }
    }

    #[test]
    fn levels_are_ordered_none_read_write() {
        assert!(Level::None < Level::Read && Level::Read < Level::Write);
        assert_eq!(Level::default(), Level::None);
        for (level, text) in [
            (Level::None, "none"),
            (Level::Read, "read"),
            (Level::Write, "write"),
        ] {
            assert_eq!(level.as_str(), text);
        }
    }

    fn key_with(extra: &str) -> String {
        format!("[[keys]]\nname = \"m\"\nsha256 = \"{HASH}\"\naccess = \"read\"\n{extra}\n")
    }

    #[test]
    fn mail_defaults_to_none() {
        let cfg = load(&base("https://mail.example.com", "", &key("c"), "UTC")).unwrap();
        assert_eq!(cfg.keys[0].mail, MailAccess::None);
    }

    #[test]
    fn parses_mail_read() {
        let cfg = load(&base(
            "https://mail.example.com",
            "",
            &key_with("mail = \"read\""),
            "UTC",
        ))
        .unwrap();
        assert_eq!(cfg.keys[0].mail, MailAccess::Read);
        let none = load(&base(
            "https://mail.example.com",
            "",
            &key_with("mail = \"none\""),
            "UTC",
        ))
        .unwrap();
        assert_eq!(none.keys[0].mail, MailAccess::None);
    }

    #[test]
    fn parses_mail_write_and_send() {
        for (level, expected) in [("write", MailAccess::Write), ("send", MailAccess::Send)] {
            let keys = key_with(&format!("mail = \"{level}\""));
            let cfg = load(&base("https://mail.example.com", "", &keys, "UTC")).unwrap();
            assert_eq!(cfg.keys[0].mail, expected);
            assert_eq!(expected.as_str(), level);
        }
    }

    fn with_mail(table: &str) -> Result<Config, ConfigError> {
        load(&format!(
            "{}\n[mail]\n{table}\n",
            base("https://mail.example.com", "", &key("c"), "UTC")
        ))
    }

    #[test]
    fn sending_is_not_configured_by_default() {
        let cfg = load(&base("https://mail.example.com", "", &key("c"), "UTC")).unwrap();
        assert_eq!(cfg.mail.send_allowed_recipients, None);
        assert_eq!(cfg.mail.send_limit_per_day, 20);
        // The [mail] table alone configures no recipients either.
        let cfg = with_mail("send_limit_per_day = 5").unwrap();
        assert_eq!(cfg.mail.send_allowed_recipients, None);
    }

    #[test]
    fn parses_send_allowed_recipients() {
        let cfg = with_mail(
            "send_allowed_recipients = [\"*@Example.com\", \"Friend@Example.ORG\", \"*\"]\n\
             send_limit_per_day = 3",
        )
        .unwrap();
        assert_eq!(
            cfg.mail.send_allowed_recipients,
            Some(vec![
                AllowedRecipient::Domain("example.com".into()),
                AllowedRecipient::Address("friend@example.org".into()),
                AllowedRecipient::Anyone,
            ])
        );
        assert_eq!(cfg.mail.send_limit_per_day, 3);
    }

    #[test]
    fn rejects_malformed_allowed_recipients() {
        for bad in [
            "",
            "example.com",
            "*@",
            "@example.com",
            "a@",
            "a@b@example.com",
            "a b@example.com",
            "*@*.example.com",
            "a*@example.com",
            "*@exa mple.com",
            "**",
            "*@example.com,bob@example.com",
        ] {
            let err = with_mail(&format!("send_allowed_recipients = [\"{bad}\"]"));
            assert!(err.is_err(), "{bad:?}");
        }
        // An empty list would read as "configured" and allow nobody.
        let err = with_mail("send_allowed_recipients = []").unwrap_err();
        assert!(err.to_string().contains("send_allowed_recipients"), "{err}");
        // The error names no entry of the list beyond the faulty one's position.
        let err =
            with_mail("send_allowed_recipients = [\"ok@example.com\", \"nope\"]").unwrap_err();
        assert!(err.to_string().contains("entry 2"), "{err}");
    }

    #[test]
    fn allowlist_matches_whole_addresses_without_regard_to_case() {
        let address = AllowedRecipient::parse("Friend@Example.org").unwrap();
        assert!(address.allows("friend@example.org"));
        assert!(address.allows("FRIEND@EXAMPLE.ORG"));
        for other in [
            "friend@example.com",
            "other@example.org",
            "friend@example.org.example.net",
            "xfriend@example.org",
            "friend@sub.example.org",
        ] {
            assert!(!address.allows(other), "{other}");
        }
    }

    #[test]
    fn domain_entry_matches_that_domain_only() {
        let domain = AllowedRecipient::parse("*@example.com").unwrap();
        assert!(domain.allows("bob@example.com"));
        assert!(domain.allows("Bob@EXAMPLE.com"));
        for other in [
            "bob@sub.example.com",
            "bob@example.com.example.org",
            "bob@example.org",
            "example.com",
            "bob@example.com@example.org",
        ] {
            assert!(!domain.allows(other), "{other}");
        }
        assert!(AllowedRecipient::Anyone.allows("anyone@example.net"));
    }

    /// M2: only ASCII letters are folded. U+212A (the Kelvin sign) becomes
    /// "k" under Unicode lower-casing and is another address.
    #[test]
    fn allowlist_folds_ascii_case_only() {
        let kelvin_ob = "\u{212A}ob@example.com";
        let entry = AllowedRecipient::parse("kob@example.com").unwrap();
        assert!(entry.allows("Kob@Example.COM"));
        assert!(!entry.allows(kelvin_ob));
        let domain = AllowedRecipient::parse("*@kite.example.com").unwrap();
        assert!(!domain.allows("bob@\u{212A}ite.example.com"));
        // A non-ASCII entry stays what was written and matches only itself.
        let written = AllowedRecipient::parse(kelvin_ob).unwrap();
        assert_eq!(written, AllowedRecipient::Address(kelvin_ob.to_string()));
        assert!(written.allows("\u{212A}OB@EXAMPLE.COM"));
        assert!(!written.allows("kob@example.com"));
    }

    #[test]
    fn send_limit_per_day_is_1_to_1000() {
        for bad in ["0", "1001"] {
            assert!(
                with_mail(&format!("send_limit_per_day = {bad}")).is_err(),
                "{bad}"
            );
        }
        for (ok, n) in [("1", 1), ("1000", 1000)] {
            let cfg = with_mail(&format!("send_limit_per_day = {ok}")).unwrap();
            assert_eq!(cfg.mail.send_limit_per_day, n);
        }
    }

    #[test]
    fn rejects_unknown_mail_level() {
        for level in ["admin", "Read", "SEND", ""] {
            let keys = key_with(&format!("mail = \"{level}\""));
            assert!(
                load(&base("https://mail.example.com", "", &keys, "UTC")).is_err(),
                "{level:?}"
            );
        }
    }
    #[test]
    fn limits_have_defaults_and_can_be_set() {
        let cfg = load(&base("https://mail.example.com", "", &key("c"), "UTC")).unwrap();
        assert_eq!(
            (cfg.limits.writes_per_day, cfg.limits.deletes_per_day),
            (300, 50)
        );
        let toml = format!(
            "limits = {{ writes_per_day = 5, deletes_per_day = 2, header_timeout_secs = 3 }}\n{}",
            base("https://mail.example.com", "", &key("c"), "UTC")
        );
        let cfg = load(&toml).unwrap();
        assert_eq!(
            (
                cfg.limits.writes_per_day,
                cfg.limits.deletes_per_day,
                cfg.limits.header_timeout_secs
            ),
            (5, 2, 3)
        );
        for bad in [0u32, 100_001] {
            let toml = format!(
                "limits = {{ writes_per_day = {bad} }}\n{}",
                base("https://mail.example.com", "", &key("c"), "UTC")
            );
            let err = load(&toml).unwrap_err();
            assert!(err.to_string().contains("writes_per_day"), "{err}");
        }
    }

    /// Keys of earlier versions do not stop the server: they are ignored
    /// and named in a warning.
    #[test]
    fn removed_keys_are_accepted_with_a_warning() {
        let plain = load(&base("https://mail.example.com", "", &key("c"), "UTC")).unwrap();
        let unused = |cfg: &Config| -> Vec<String> {
            let named = |w: &&String| w.starts_with("no longer used");
            cfg.warnings().iter().filter(named).cloned().collect()
        };
        assert!(unused(&plain).is_empty(), "{:?}", plain.warnings());
        let toml = format!(
            "limits = {{ calls_per_minute = 120, deletes_per_day = 7 }}\n\
             mail.authserv_id = \"mx.example.com\"\n{}",
            base("https://mail.example.com", "", &key("c"), "UTC")
        );
        let cfg = load(&toml).unwrap();
        assert_eq!(cfg.limits.deletes_per_day, 7, "the rest still counts");
        assert_eq!(
            unused(&cfg),
            [
                "no longer used: limits.calls_per_minute (remove it from the configuration)",
                "no longer used: mail.authserv_id (remove it from the configuration)"
            ]
        );
        // Whatever they were set to.
        let odd = format!(
            "limits.calls_per_minute = 0\nmail.authserv_id = \"\"\n{}",
            base("https://mail.example.com", "", &key("c"), "UTC")
        );
        assert_eq!(unused(&load(&odd).unwrap()).len(), 2);
    }

    #[test]
    fn password_expiry_warnings() {
        let toml = base(
            "https://mail.example.com",
            "password_expires = \"2027-01-10\"",
            &key("c"),
            "UTC",
        );
        let cfg = load(&toml).unwrap();
        let day = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert!(cfg.expiry_warning(day("2026-12-01")).is_none(), "far away");
        assert!(
            cfg.expiry_warning(day("2026-12-30"))
                .unwrap()
                .contains("expires on 2027-01-10")
        );
        assert!(
            cfg.expiry_warning(day("2027-01-11"))
                .unwrap()
                .contains("expired")
        );
    }

    #[test]
    fn readable_password_file_is_flagged() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            &base("https://mail.example.com", "", &key("c"), "UTC"),
        );
        std::fs::set_permissions(
            dir.path().join("app-password"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(
            Config::load(&p)
                .unwrap()
                .warnings()
                .iter()
                .any(|w| w.contains("readable by others"))
        );
        std::fs::set_permissions(
            dir.path().join("app-password"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert!(
            Config::load(&p)
                .unwrap()
                .warnings()
                .iter()
                .all(|w| !w.contains("readable by others"))
        );
    }
}
