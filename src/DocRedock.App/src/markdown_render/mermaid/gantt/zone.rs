use jiff::{
    civil::DateTime,
    tz::{AmbiguousOffset, TimeZone},
    Timestamp,
};

use super::{
    civil_from_days,
    clock::{DAY, HOUR, MINUTE, SECOND},
    dates::ParsedTime,
};

const DATE_RANGE: &str = "Gantt time is outside the valid date range";

/// No directive means the original UTC chart, including its timestamp bounds.
#[derive(Default)]
pub(super) struct Zone(Option<TimeZone>);

impl Zone {
    pub(super) fn parse(name: &str) -> Result<Self, &'static str> {
        const UNKNOWN: &str = "Gantt timezone needs an IANA time zone name";
        if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'))
        {
            return Err(UNKNOWN);
        }
        let zone = TimeZone::get(name).map_err(|_| UNKNOWN)?;
        if zone.is_unknown() {
            return Err(UNKNOWN);
        }
        Ok(Self(Some(zone)))
    }

    pub(super) fn name(&self) -> Option<&str> {
        self.0.as_ref().and_then(TimeZone::iana_name)
    }

    pub(super) fn is_named(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn input(&self, time: ParsedTime) -> Result<i64, &'static str> {
        match time {
            ParsedTime::Absolute(instant) => Ok(instant),
            ParsedTime::Civil(wall) => {
                let Some(zone) = &self.0 else { return Ok(wall) };
                let ambiguity = zone.to_ambiguous_timestamp(datetime(wall)?);
                match ambiguity.offset() {
                    AmbiguousOffset::Gap { .. } => Err("Gantt local time does not exist in its timezone; supply a numeric UTC offset"),
                    AmbiguousOffset::Fold { .. } => Err("Gantt local time is ambiguous in its timezone; supply a numeric UTC offset"),
                    _ => ambiguity.unambiguous().map(|ts| ts.as_millisecond()).map_err(|_| DATE_RANGE),
                }
            }
        }
    }

    /// Calendar arithmetic lands after a gap or on the first occurrence of a fold.
    pub(super) fn calendar_time(&self, wall: i64) -> Result<i64, &'static str> {
        let Some(zone) = &self.0 else { return Ok(wall) };
        zone.to_timestamp(datetime(wall)?)
            .map(|ts| ts.as_millisecond())
            .map_err(|_| DATE_RANGE)
    }

    pub(super) fn offset(&self, instant: i64) -> Result<i64, &'static str> {
        let Some(zone) = &self.0 else { return Ok(0) };
        let ts = Timestamp::from_millisecond(instant).map_err(|_| DATE_RANGE)?;
        Ok(i64::from(zone.to_offset(ts).seconds()) * SECOND)
    }

    pub(super) fn wall(&self, instant: i64) -> Result<i64, &'static str> {
        Ok(instant + self.offset(instant)?)
    }

    /// UTC range with a constant offset. A clock tick may only use this offset
    /// up to (but excluding) the next transition.
    pub(super) fn segment(&self, first: i64, last: i64) -> Result<(i64, i64), &'static str> {
        let Some(zone) = &self.0 else {
            return Ok((last, 0));
        };
        let ts = Timestamp::from_millisecond(first).map_err(|_| DATE_RANGE)?;
        let offset = i64::from(zone.to_offset(ts).seconds()) * SECOND;
        let end = zone.following(ts).next().map_or(last, |transition| {
            last.min(transition.timestamp().as_millisecond() - 1)
        });
        Ok((end, offset))
    }
}

fn datetime(wall: i64) -> Result<DateTime, &'static str> {
    let (year, month, day) = civil_from_days(wall.div_euclid(DAY));
    let year = i16::try_from(year).map_err(|_| DATE_RANGE)?;
    let time = wall.rem_euclid(DAY);
    DateTime::new(
        year,
        month as i8,
        day as i8,
        (time / HOUR) as i8,
        (time % HOUR / MINUTE) as i8,
        (time % MINUTE / SECOND) as i8,
        ((time % SECOND) * 1_000_000) as i32,
    )
    .map_err(|_| DATE_RANGE)
}
