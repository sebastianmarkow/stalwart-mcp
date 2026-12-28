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

/// What a client's key may do with one side, the calendar (events), the
/// tasks or the contacts: nothing, read, or read and write. Ordered: a higher level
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

/// How the server writes its log: one line of text, or one JSON object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

/// Whether a key with these levels may do nothing at all.
pub fn grants_nothing(calendar: Level, tasks: Level, contacts: Level, mail: MailAccess) -> bool {
    [calendar, tasks, contacts] == [Level::None; 3] && mail == MailAccess::None
}

/// What a client's key may do with mail. The levels are a ladder, in this
/// order: each includes the one before it (`tools::refusal`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum MailAccess {
    /// No mail tools.
    #[default]
    None,
    /// The read-only mail tools.
    Read,
    /// The read tools, plus drafts and organising mail.
    Write,
    /// All of `Write`, plus sending drafts.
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
    /// Level for contacts.
    pub contacts: Level,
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
    /// How every log line is written (`log_format`).
    pub log_format: LogFormat,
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
    send_allowed_recipients: Option<Vec<String>>,
    send_limit_per_day: Option<u32>,
}

/// Per-key limits.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Calls that change data without deleting it (create_event,
    /// update_event, create_task, update_task, create_contact, update_contact,
    /// create_draft, organize_email) per key per UTC day.
    pub writes_per_day: u32,
    /// Deletions (delete_item, delete_contact, delete_draft, organize_email
    /// into the trash or Junk) per key per UTC day.
    pub deletes_per_day: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            writes_per_day: 300,
            deletes_per_day: 50,
        }
    }
}

impl Limits {
    fn checked(self) -> Result<Limits, ConfigError> {
        if self.writes_per_day == 0 || self.writes_per_day > 100_000 {
            return Err(invalid("limits.writes_per_day is 1 to 100000"));
        }
        if self.deletes_per_day > 100_000 {
            return Err(invalid("limits.deletes_per_day is 0 to 100000"));
        }
        Ok(self)
    }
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
    limits: Limits,
    #[serde(default)]
    mail: RawMail,
    #[serde(default)]
    log_format: LogFormat,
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
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKey {
    name: String,
    sha256: String,
    #[serde(default)]
    calendar: Level,
    #[serde(default)]
    tasks: Level,
    #[serde(default)]
    contacts: Level,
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
        let limits = raw.limits.checked()?;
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
        let keys = keys(raw.keys)?;
        let listen = raw
            .listen
            .unwrap_or(SocketAddr::from(([127, 0, 0, 1], 8080)));
        let allowed_hosts = allowed_hosts(listen, raw.allowed_hosts);
        let mail = mail(raw.mail)?;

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
            mail,
            log_format: raw.log_format,
            warnings,
        })
    }
}

/// The keys as configured: named, each name and each key once, and none that
/// grants nothing.
fn keys(raw: Vec<RawKey>) -> Result<Vec<KeyConfig>, ConfigError> {
    if raw.is_empty() {
        return Err(invalid("at least one [[keys]] entry is required"));
    }
    let mut keys: Vec<KeyConfig> = Vec::with_capacity(raw.len());
    for k in raw {
        if k.name.is_empty() {
            return Err(invalid("key name must not be empty"));
        }
        if keys.iter().any(|existing| existing.name == k.name) {
            return Err(invalid(format!("duplicate key name \"{}\"", k.name)));
        }
        let sha256 = parse_hash(&k.name, &k.sha256)?;
        if let Some(existing) = keys.iter().find(|existing| existing.sha256 == sha256) {
            return Err(invalid(format!(
                "keys \"{}\" and \"{}\" have the same sha256: give each client its own key",
                existing.name, k.name
            )));
        }
        if grants_nothing(k.calendar, k.tasks, k.contacts, k.mail) {
            return Err(invalid(format!(
                "key \"{}\" grants nothing: set calendar, tasks, contacts or mail",
                k.name
            )));
        }
        keys.push(KeyConfig {
            name: k.name,
            sha256,
            calendar: k.calendar,
            tasks: k.tasks,
            contacts: k.contacts,
            mail: k.mail,
        });
    }
    Ok(keys)
}

/// The `Host` values accepted: loopback names, the listen address, and the
/// configured ones.
fn allowed_hosts(listen: SocketAddr, configured: Vec<String>) -> Vec<String> {
    let port = listen.port();
    let mut hosts: Vec<String> = vec![
        "localhost".into(),
        "127.0.0.1".into(),
        "[::1]".into(),
        format!("localhost:{port}"),
        format!("127.0.0.1:{port}"),
        format!("[::1]:{port}"),
        listen.ip().to_string(),
        listen.to_string(),
    ];
    hosts.extend(configured);
    hosts.sort();
    hosts.dedup();
    hosts
}

/// The mail settings as configured. The messages name an entry by its
/// position, never by what it holds.
fn mail(raw: RawMail) -> Result<MailConfig, ConfigError> {
    let send_allowed_recipients = raw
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
    let send_limit_per_day = raw.send_limit_per_day.unwrap_or(DEFAULT_SEND_LIMIT_PER_DAY);
    if !(1..=MAX_SEND_LIMIT_PER_DAY).contains(&send_limit_per_day) {
        return Err(invalid("mail.send_limit_per_day is 1 to 1000"));
    }
    Ok(MailConfig {
        send_allowed_recipients,
        send_limit_per_day,
    })
}

impl Config {
    /// Problems found while loading that do not stop the server.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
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
        format!(
            "[[keys]]\nname = \"{name}\"\nsha256 = \"{HASH}\"\ncalendar = \"write\"\n\
             tasks = \"write\"\n"
        )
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
    fn log_format_is_text_by_default_and_reads_json() {
        let toml = |extra: &str| {
            format!(
                "{extra}\n{}",
                base("https://mail.example.com", "", &key("c"), "UTC")
            )
        };
        assert_eq!(load(&toml("")).unwrap().log_format, LogFormat::Text);
        for (value, format) in [("text", LogFormat::Text), ("json", LogFormat::Json)] {
            let cfg = load(&toml(&format!("log_format = \"{value}\""))).unwrap();
            assert_eq!(cfg.log_format, format, "{value}");
        }
    }

    #[test]
    fn log_format_rejects_other_values() {
        for value in ["xml", "JSON", "", "pretty"] {
            let toml = format!(
                "log_format = \"{value}\"\n{}",
                base("https://mail.example.com", "", &key("c"), "UTC")
            );
            assert!(load(&toml).is_err(), "{value:?} is accepted");
        }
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

    /// With one key under two names, the levels of only one of them would
    /// count, and the log would name only that one.
    #[test]
    fn rejects_one_key_under_two_names() {
        let upper = key("second").replace(HASH, &HASH.to_uppercase());
        let keys = format!("{}{upper}", key("first"));
        let err = load(&base("https://mail.example.com", "", &keys, "UTC")).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("\"first\" and \"second\""), "{msg}");
        assert!(!msg.to_lowercase().contains(HASH), "{msg}");
    }

    #[test]
    fn rejects_empty_keys() {
        let err = load(&base("https://mail.example.com", "", "", "UTC")).unwrap_err();
        assert!(err.to_string().contains("keys"), "{err}");
    }

    #[test]
    fn rejects_malformed_hash() {
        let keys = "[[keys]]\nname = \"c\"\nsha256 = \"abc\"\ncalendar = \"read\"\n";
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
    fn a_key_names_each_level() {
        assert_eq!(
            levels_of("calendar = \"write\"\ntasks = \"read\""),
            (Level::Write, Level::Read, MailAccess::None)
        );
        assert_eq!(
            levels_of("calendar = \"none\"\ntasks = \"write\"\nmail = \"send\""),
            (Level::None, Level::Write, MailAccess::Send)
        );
    }

    #[test]
    fn a_level_left_out_is_none() {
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
            "calendar = \"none\"\ntasks = \"none\"\ncontacts = \"none\"\nmail = \"none\"",
        ] {
            let err = load(&bare_key(levels)).expect_err(levels).to_string();
            assert!(
                err.contains("key \"c\" grants nothing"),
                "{levels:?}: {err}"
            );
            // What to set is named.
            let sides = "calendar, tasks, contacts or mail";
            assert!(err.contains(sides), "{levels:?}: {err}");
        }
    }

    /// The contacts level is one of its own: off unless a key names it.
    #[test]
    fn a_key_for_contacts_alone_is_accepted() {
        let contacts_of = |levels| load(&bare_key(levels)).unwrap().keys[0].contacts;
        assert_eq!(contacts_of("contacts = \"read\""), Level::Read);
        assert_eq!(contacts_of("contacts = \"write\""), Level::Write);
        assert_eq!(contacts_of("mail = \"send\""), Level::None);
        assert!(load(&bare_key("contacts = \"send\"")).is_err());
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
            "tasks = \"admin\"",
            "calendar = \"admin\"",
            // Mail's "send" is no calendar or tasks level.
            "tasks = \"send\"",
            "calendar = \"read\"\ntasks = \"Write\"",
        ] {
            assert!(load(&bare_key(levels)).is_err(), "{levels:?}");
        }
    }

    fn key_with(extra: &str) -> String {
        format!("[[keys]]\nname = \"m\"\nsha256 = \"{HASH}\"\ncalendar = \"read\"\n{extra}\n")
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
            "limits = {{ writes_per_day = 5, deletes_per_day = 2 }}\n{}",
            base("https://mail.example.com", "", &key("c"), "UTC")
        );
        let cfg = load(&toml).unwrap();
        assert_eq!(
            (cfg.limits.writes_per_day, cfg.limits.deletes_per_day),
            (5, 2)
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

    /// Settings of earlier versions are unknown settings: nothing is
    /// deployed that has them, so none is accepted and ignored.
    #[test]
    fn settings_of_earlier_versions_are_rejected() {
        let plain = || base("https://mail.example.com", "", &key("c"), "UTC");
        for earlier in [
            "limits.calls_per_minute = 120",
            "limits.header_timeout_secs = 10",
            "mail.authserv_id = \"mx.example.com\"",
        ] {
            let toml = format!("{earlier}\n{}", plain());
            assert!(load(&toml).is_err(), "{earlier}");
        }
        let expiry = base(
            "https://mail.example.com",
            "password_expires = \"2027-01-10\"",
            &key("c"),
            "UTC",
        );
        assert!(load(&expiry).is_err());
        // The shorthand for both sides of a key.
        assert!(load(&bare_key("access = \"write\"")).is_err());
        assert!(load(&plain()).is_ok(), "the control");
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
