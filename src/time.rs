//! Times as callers write them: range bounds, zone names, and local times
//! that a zone has twice or not at all.

use calcard::common::timezone::Tz;
use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};

use crate::error::ToolError;

/// A range bound: `YYYY-MM-DD`, local `YYYY-MM-DDTHH:MM[:SS]` (in `tz`), or
/// RFC 3339 with an offset.
pub fn parse_bound(s: &str, tz: chrono_tz::Tz) -> Result<DateTime<Utc>, ToolError> {
    let bad = || {
        ToolError::invalid(format!(
            "{s:?} is not a date (YYYY-MM-DD) or date-time (YYYY-MM-DDTHH:MM[:SS], optionally with an offset)"
        ))
    };
    use chrono::Datelike;
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        if !(1..=9999).contains(&dt.year()) {
            return Err(bad());
        }
        return Ok(dt.with_timezone(&Utc));
    }
    let naive = if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if !(1..=9999).contains(&d.year()) {
            return Err(bad());
        }
        d.and_hms_opt(0, 0, 0).ok_or_else(bad)?
    } else {
        let t = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
            .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M"))
            .map_err(|_| bad())?;
        if !(1..=9999).contains(&t.year()) {
            return Err(bad());
        }
        t
    };
    resolve_local(Tz::from(tz), naive)
        .map(|d| d.with_timezone(&Utc))
        .ok_or_else(bad)
}

pub fn parse_tz(name: Option<&str>, default: chrono_tz::Tz) -> Result<chrono_tz::Tz, ToolError> {
    match name {
        None => Ok(default),
        Some(n) => n
            .parse()
            .map_err(|_| ToolError::invalid(format!("{n:?} is not an IANA time zone"))),
    }
}

/// The instant `utc` (RFC 3339) as a local time with the offset of `tz`;
/// anything else as it is.
pub fn in_zone(utc: &str, tz: chrono_tz::Tz) -> String {
    DateTime::parse_from_rfc3339(utc).map_or_else(
        |_| utc.to_string(),
        |t| {
            t.with_timezone(&tz)
                .to_rfc3339_opts(SecondsFormat::Secs, true)
        },
    )
}

/// A local time in `zone`: the earlier offset in a fold, shifted forward
/// across a gap (RFC 5545, 3.3.5).
pub fn resolve_local(zone: Tz, local: NaiveDateTime) -> Option<DateTime<Tz>> {
    use chrono::offset::LocalResult;
    match zone.from_local_datetime(&local) {
        LocalResult::Single(t) => Some(t),
        LocalResult::Ambiguous(earlier, _) => Some(earlier),
        // In a gap, use the offset in force before it: resolve an earlier
        // local time that exists and move forward by the same amount.
        LocalResult::None => (1..=4).find_map(|step| {
            let back = chrono::TimeDelta::minutes(30 * step);
            zone.from_local_datetime(&(local - back))
                .earliest()
                .map(|t| t + back)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instant_is_shown_with_the_offset_of_its_day() {
        let berlin = chrono_tz::Europe::Berlin;
        for (utc, local) in [
            ("2026-11-02T14:00:00Z", "2026-11-02T15:00:00+01:00"),
            ("2026-07-01T22:30:05Z", "2026-07-02T00:30:05+02:00"),
            // The hour that Berlin has twice.
            ("2026-10-25T00:30:00Z", "2026-10-25T02:30:00+02:00"),
            ("2026-10-25T01:30:00Z", "2026-10-25T02:30:00+01:00"),
            ("yesterday", "yesterday"),
        ] {
            assert_eq!(in_zone(utc, berlin), local);
        }
        let utc = "2026-11-02T14:00:00Z";
        assert_eq!(in_zone(utc, chrono_tz::UTC), utc);
    }

    #[test]
    fn a_time_zone_is_an_iana_name_or_the_default() {
        let berlin = chrono_tz::Europe::Berlin;
        assert_eq!(parse_tz(None, berlin), Ok(berlin));
        assert_eq!(
            parse_tz(Some("America/New_York"), berlin),
            Ok(chrono_tz::America::New_York)
        );
        for bad in ["Mars/Olympus", "", "+02:00"] {
            assert!(
                matches!(
                    parse_tz(Some(bad), berlin),
                    Err(ToolError::InvalidArgument(_))
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn parse_bound_forms() {
        let berlin = chrono_tz::Europe::Berlin;
        assert_eq!(
            parse_bound("2026-02-02", berlin).unwrap().to_rfc3339(),
            "2026-02-01T23:00:00+00:00"
        );
        assert_eq!(
            parse_bound("2026-07-01T10:00", berlin)
                .unwrap()
                .to_rfc3339(),
            "2026-07-01T08:00:00+00:00"
        );
        assert_eq!(
            parse_bound("2026-07-01T10:00:00Z", berlin)
                .unwrap()
                .to_rfc3339(),
            "2026-07-01T10:00:00+00:00"
        );
        assert!(parse_bound("tomorrow", berlin).is_err());
        // 02:30 does not exist in Berlin on 2027-03-28: read as 03:30 CEST.
        assert_eq!(
            parse_bound("2027-03-28T02:30", berlin)
                .unwrap()
                .to_rfc3339(),
            "2027-03-28T01:30:00+00:00"
        );
    }

    #[test]
    fn parse_bound_rejects_years_outside_1_to_9999() {
        for s in [
            "-262143-01-01",
            "0000-01-01",
            "+262142-12-31",
            "10000-01-01",
        ] {
            assert!(
                parse_bound(s, chrono_tz::America::Los_Angeles).is_err(),
                "{s}"
            );
        }
    }
}
