//! The schedule of a `CRON(…)`: what one can say, and when it comes up.
//!
//! Zones are the ones that come with this build, never the machine's, so every server on a
//! log agrees on when a schedule comes up.

use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::Timestamp;
use jiff::tz::{TimeZone, TimeZoneDatabase};

use crate::ast::{BinaryOp, Cron, Expr, ExprKind, Literal, Name, Select, Source};
use crate::diagnostic::{Diagnostic, Result};

/// What the layer appends each time a schedule comes up.
pub const TICKED: &str = "system.cron.ticked";

const UTC: &str = "UTC";

const FIELDS: [&str; 5] = ["minute", "hour", "day of month", "month", "day of week"];

const EXAMPLE: &str = "a schedule is minute, hour, day of month, month and day of week: \
                       `'0 9 * * 1-5'` is 9:00 from Monday to Friday";

impl Cron {
    pub(crate) fn new(schedule: Name, time_zone: Option<Name>) -> Result<Self> {
        let fields: Vec<&str> = schedule.value.split_whitespace().collect();
        if fields.len() != FIELDS.len() {
            let message = format!("a schedule has 5 fields, and this has {}", fields.len());
            return Err(Diagnostic::new(message, schedule.at).hint(EXAMPLE));
        }
        for (n, field) in fields.iter().enumerate() {
            let mut alone = ["*"; FIELDS.len()];
            alone[n] = field;
            if !is_standard(field) || parse(&alone.join(" ")).is_none() {
                let message = format!("`{field}` isn't valid as the {}", FIELDS[n]);
                return Err(Diagnostic::new(message, schedule.at).hint(EXAMPLE));
            }
        }
        let zone = time_zone.unwrap_or_else(|| UTC.into());
        let Some(known) = find(&zone.value) else {
            let zones = TimeZoneDatabase::bundled();
            let zones: Vec<String> = zones.available().map(|name| name.to_string()).collect();
            let problem =
                Diagnostic::new(format!("no time zone is called `{}`", zone.value), zone.at)
                    .hint("use an IANA name, such as 'America/Los_Angeles'");
            let zones = zones.iter().map(String::as_str);
            return Err(problem.did_you_mean(&zone.value, zones, str::to_owned));
        };
        let cron = Self {
            schedule: Name {
                value: fields.join(" "),
                at: schedule.at,
            },
            time_zone: Name {
                value: known.iana_name().unwrap_or(UTC).to_owned(),
                at: zone.at,
            },
        };
        let start = Timestamp::UNIX_EPOCH.to_zoned_datetime(known);
        if parse(&cron.schedule.value).is_none_or(|p| p.find_next_occurrence(&start, true).is_err())
        {
            let message = format!("`{}` never comes up", cron.schedule.value);
            return Err(Diagnostic::new(message, cron.schedule.at));
        }
        Ok(cron)
    }

    /// The last time it came up, at `now` or before.
    pub fn latest(&self, now: Timestamp) -> Option<Timestamp> {
        let now = now.to_zoned_datetime(find(&self.time_zone.value)?);
        let latest = parse(&self.schedule.value)?.find_previous_occurrence(&now, true);
        Some(latest.ok()?.timestamp())
    }

    /// `query`, which reads this alone, as a query of the ticks that are this schedule's.
    pub(crate) fn ticks(&self, query: &Select) -> Select {
        let and = |left: Expr, right: Expr| binary(BinaryOp::And, left, right);
        let own = and(
            equals("schedule", &self.schedule),
            equals("time_zone", &self.time_zone),
        );
        Select {
            from: vec![Source::Event {
                name: TICKED.into(),
                version: None,
            }],
            filter: Some(match query.filter.clone() {
                Some(filter) => and(own, filter),
                None => own,
            }),
            ..query.clone()
        }
    }
}

/// Whether it has only what every cron reads: no `L`, `W`, `#` or `?`.
fn is_standard(field: &str) -> bool {
    let is_name = |word: &str| word.is_empty() || word.len() == 3;
    field
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "*,-/".contains(c))
        && field.split(|c: char| !c.is_ascii_alphabetic()).all(is_name)
}

fn parse(schedule: &str) -> Option<croner::Cron> {
    let parser = CronParser::builder()
        .seconds(Seconds::Disallowed)
        .year(Year::Disallowed)
        .fixed_time_rule(FixedTimeRule::NoWildcard)
        .build();
    parser.parse(schedule).ok()
}

fn find(time_zone: &str) -> Option<TimeZone> {
    TimeZoneDatabase::bundled().get(time_zone).ok()
}

fn equals(column: &str, value: &Name) -> Expr {
    let column = ExprKind::Column {
        qualifier: None,
        name: column.into(),
    };
    let value = ExprKind::Literal(Literal::String(value.value.clone()));
    binary(BinaryOp::Eq, column.into(), value.into())
}

fn binary(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    ExprKind::Binary { op, left, right }.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cron(schedule: &str, time_zone: &str) -> Cron {
        Cron::new(schedule.into(), Some(time_zone.into())).expect("a schedule")
    }

    /// Every time it comes up after `from`, up to `to`, going back from `to`.
    fn between(cron: &Cron, from: &str, to: &str) -> Vec<String> {
        let from: Timestamp = from.parse().expect("a timestamp");
        let mut now: Timestamp = to.parse().expect("a timestamp");
        let mut times = Vec::new();
        while let Some(at) = cron.latest(now).filter(|at| *at > from) {
            times.push(at.to_string());
            now = at - jiff::SignedDuration::from_secs(1);
        }
        times.reverse();
        times
    }

    #[test]
    fn a_schedule_follows_its_zone() {
        let cron = cron("0 9 * * 1-5", "America/Los_Angeles");
        let times = between(&cron, "2026-03-05T00:00:00Z", "2026-03-10T00:00:00Z");
        // Thursday and Friday in winter time, then Monday in summer time.
        let expected = [
            "2026-03-05T17:00:00Z",
            "2026-03-06T17:00:00Z",
            "2026-03-09T16:00:00Z",
        ];
        assert_eq!(times, expected);
    }

    #[test]
    fn a_time_that_clocks_skip_comes_up_once_when_they_jump() {
        // 02:00 to 03:00 didn't happen on March 8.
        let (from, to) = ("2026-03-08T08:00:00Z", "2026-03-08T12:30:00Z");
        let zone = "America/Los_Angeles";
        let fixed = between(&cron("30 2 * * *", zone), from, to);
        assert_eq!(fixed, ["2026-03-08T10:00:00Z"]);
        let several = between(&cron("0,30 2 * * *", zone), from, to);
        assert_eq!(several, ["2026-03-08T10:00:00Z"]);
        let repeating = between(&cron("30 * * * *", zone), from, to);
        let expected = [
            "2026-03-08T08:30:00Z",
            "2026-03-08T09:30:00Z",
            "2026-03-08T10:30:00Z",
            "2026-03-08T11:30:00Z",
            "2026-03-08T12:30:00Z",
        ];
        assert_eq!(repeating, expected);
    }

    #[test]
    fn a_time_that_clocks_repeat_comes_up_once_unless_it_has_a_star() {
        // 01:00 to 02:00 happened twice on November 1.
        let (from, to) = ("2026-11-01T07:30:00Z", "2026-11-01T10:30:00Z");
        let zone = "America/Los_Angeles";
        let fixed = between(&cron("30 1 * * *", zone), from, to);
        assert_eq!(fixed, ["2026-11-01T08:30:00Z"]);
        let repeating = between(&cron("30 * * * *", zone), from, to);
        let expected = [
            "2026-11-01T08:30:00Z",
            "2026-11-01T09:30:00Z",
            "2026-11-01T10:30:00Z",
        ];
        assert_eq!(repeating, expected);
    }

    #[test]
    fn a_rare_day_comes_up() {
        let cron = cron("0 0 29 2 *", "UTC");
        let latest = cron.latest("2027-06-01T00:00:00Z".parse().expect("a timestamp"));
        assert_eq!(latest.expect("one").to_string(), "2024-02-29T00:00:00Z");
    }
}
