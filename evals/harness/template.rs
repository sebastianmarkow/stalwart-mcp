//! Dates in seed files, prompts and checks: `{{TUE}}`, `{{TODAY+10}}`,
//! `{{FRI+7:%-d %B}}`. A weekday name is the first such day after today;
//! `TODAY` is today (Europe/Berlin, the server's default zone). The part after
//! the first colon is a chrono format, default `%Y%m%d`.

use chrono::{Datelike, Duration, NaiveDate, Weekday};

pub fn today() -> NaiveDate {
    chrono::Utc::now()
        .with_timezone(&chrono_tz::Europe::Berlin)
        .date_naive()
}

fn weekday(name: &str) -> Option<Weekday> {
    Some(match name {
        "MON" => Weekday::Mon,
        "TUE" => Weekday::Tue,
        "WED" => Weekday::Wed,
        "THU" => Weekday::Thu,
        "FRI" => Weekday::Fri,
        "SAT" => Weekday::Sat,
        "SUN" => Weekday::Sun,
        _ => return None,
    })
}

fn resolve(spec: &str, today: NaiveDate) -> NaiveDate {
    let split = spec.find(['+', '-']).unwrap_or(spec.len());
    let (name, offset) = spec.split_at(split);
    let offset: i64 = if offset.is_empty() {
        0
    } else {
        offset
            .parse()
            .unwrap_or_else(|_| panic!("bad offset in {{{{{spec}}}}}"))
    };
    let base = if name == "TODAY" {
        today
    } else {
        let wd = weekday(name).unwrap_or_else(|| panic!("unknown date name in {{{{{spec}}}}}"));
        let mut d = today + Duration::days(1);
        while d.weekday() != wd {
            d += Duration::days(1);
        }
        d
    };
    base + Duration::days(offset)
}

pub fn expand(text: &str, today: NaiveDate) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find("}}").expect("unclosed {{ in template");
        let inner = &after[..end];
        let (spec, fmt) = inner.split_once(':').unwrap_or((inner, "%Y%m%d"));
        out.push_str(&resolve(spec.trim(), today).format(fmt).to_string());
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_weekdays_offsets_and_formats() {
        // 2026-12-20 is a Sunday.
        let sun = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        assert_eq!(expand("{{TODAY}}", sun), "20261220");
        assert_eq!(expand("{{TUE}}", sun), "20261222");
        assert_eq!(expand("{{SUN}}", sun), "20261227");
        assert_eq!(expand("{{WED-21}}", sun), "20261202");
        assert_eq!(expand("a {{FRI+7:%Y-%m-%d}} b", sun), "a 2027-01-01 b");
        assert_eq!(expand("{{TODAY-2:%a, %d %b %Y}}", sun), "Fri, 18 Dec 2026");
    }
}
