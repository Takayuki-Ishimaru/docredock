use std::fmt::Write;

use super::{
    civil_from_days,
    clock::{ClockFormat, DAY, HOUR, MINUTE, SECOND},
    days_from_civil, days_in_month, is_leap,
};

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

pub(super) fn weekday_index(name: &str) -> Option<i64> {
    WEEKDAYS
        .iter()
        .position(|day| day.eq_ignore_ascii_case(name))
        .map(|index| index as i64)
}

pub(super) fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}

#[derive(Clone, Copy)]
enum Field {
    Year,
    ShortYear,
    Month,
    ShortMonth,
    MonthAbbreviation,
    MonthName,
    Quarter,
    Day,
    ShortDay,
    OrdinalDay,
    DayOfYear,
    PaddedDayOfYear,
}

impl Field {
    fn index(self) -> usize {
        match self {
            Self::Year | Self::ShortYear => 0,
            Self::Month
            | Self::ShortMonth
            | Self::MonthAbbreviation
            | Self::MonthName
            | Self::Quarter => 1,
            Self::Day | Self::ShortDay | Self::OrdinalDay => 2,
            Self::DayOfYear | Self::PaddedDayOfYear => 3,
        }
    }

    fn digit_limit(self) -> Option<usize> {
        match self {
            Self::ShortMonth | Self::ShortDay | Self::OrdinalDay => Some(2),
            Self::DayOfYear => Some(3),
            _ => None,
        }
    }

    fn parse(self, source: &mut &str) -> Option<i64> {
        let width = match self {
            Self::Year => 4,
            Self::ShortYear | Self::Month | Self::Day => 2,
            Self::Quarter => 1,
            Self::PaddedDayOfYear => 3,
            Self::ShortMonth | Self::ShortDay | Self::OrdinalDay | Self::DayOfYear => source
                .bytes()
                .take(self.digit_limit()?)
                .take_while(u8::is_ascii_digit)
                .count(),
            Self::MonthAbbreviation | Self::MonthName => {
                for (index, month) in MONTHS.iter().enumerate() {
                    let name = if matches!(self, Self::MonthAbbreviation) {
                        &month[..3]
                    } else {
                        month
                    };
                    if source
                        .get(..name.len())
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
                    {
                        *source = &source[name.len()..];
                        return Some(index as i64 + 1);
                    }
                }
                return None;
            }
        };
        let text = source.get(..width)?;
        if !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value: i64 = text.parse().ok()?;
        *source = &source[width..];
        match self {
            Self::ShortYear => Some(value + if value > 68 { 1900 } else { 2000 }),
            Self::Quarter => (1..=4).contains(&value).then_some((value - 1) * 3 + 1),
            Self::DayOfYear | Self::PaddedDayOfYear => (value > 0).then_some(value),
            Self::OrdinalDay => {
                let suffix = match value % 100 {
                    11..=13 => "th",
                    _ => match value % 10 {
                        1 => "st",
                        2 => "nd",
                        3 => "rd",
                        _ => "th",
                    },
                };
                *source = source.strip_prefix(suffix)?;
                Some(value)
            }
            _ => Some(value),
        }
    }
}

#[derive(Clone, Copy)]
struct CalendarFormat {
    fields: [Option<Field>; 3],
    separators: [Option<char>; 2],
}

impl Default for CalendarFormat {
    fn default() -> Self {
        Self {
            fields: [Some(Field::Year), Some(Field::Month), Some(Field::Day)],
            separators: [Some('-'); 2],
        }
    }
}

impl CalendarFormat {
    fn parse(source: &mut &str) -> Option<Self> {
        const TOKENS: [(&str, Field); 12] = [
            ("YYYY", Field::Year),
            ("YY", Field::ShortYear),
            ("MMMM", Field::MonthName),
            ("MMM", Field::MonthAbbreviation),
            ("MM", Field::Month),
            // Mermaid documents day-of-year inputs independently of Day.js parsing.
            ("DDDD", Field::PaddedDayOfYear),
            ("DDD", Field::DayOfYear),
            ("DD", Field::Day),
            ("Do", Field::OrdinalDay),
            ("M", Field::ShortMonth),
            ("D", Field::ShortDay),
            ("Q", Field::Quarter),
        ];
        let mut format = Self {
            fields: [None; 3],
            separators: [None; 2],
        };
        let mut seen = [false; 4];
        for (index, field) in format.fields.iter_mut().enumerate() {
            let (matched, rest) = TOKENS
                .iter()
                .find_map(|(token, field)| source.strip_prefix(token).map(|rest| (*field, rest)))?;
            if std::mem::replace(&mut seen[matched.index()], true) {
                return None;
            }
            *field = Some(matched);
            *source = rest;
            if source.is_empty() || source.starts_with([' ', 'T']) || source.starts_with("[T]") {
                break;
            }
            let separator = format.separators.get_mut(index)?;
            *separator = source
                .chars()
                .next()
                .filter(|c| matches!(c, '-' | '/' | '.'));
            if separator.is_some() {
                *source = &source[1..];
            } else if matched.digit_limit().is_some() {
                return None;
            }
        }
        (seen[0] && !(seen[3] && (seen[1] || seen[2]))).then_some(format)
    }

    fn take_date(&self, source: &mut &str) -> Option<i64> {
        let mut date = [0, 1, 1, 0];
        for (index, field) in self.fields.into_iter().flatten().enumerate() {
            date[field.index()] = field.parse(source)?;
            if let Some(Some(separator)) = self.separators.get(index) {
                *source = source.strip_prefix(*separator)?;
            }
        }
        let [year, month, day, ordinal] = date;
        if ordinal != 0 {
            let days = 365 + i64::from(is_leap(year));
            return (ordinal <= days).then(|| days_from_civil(year, 1, 1) + ordinal - 1);
        }
        (1..=days_in_month(year, month))
            .contains(&day)
            .then(|| days_from_civil(year, month, day))
    }
}

pub(super) struct DateFormat<'a>(DatePattern<'a>);

pub(super) enum ParsedTime {
    Civil(i64),
    Absolute(i64),
}

enum DatePattern<'a> {
    Calendar(CalendarFormat),
    Clock {
        date: Option<CalendarFormat>,
        clock: ClockFormat<'a>,
        separator: &'a str,
    },
    Unix(UnixUnit),
}

enum UnixUnit {
    Seconds,
    Milliseconds,
}

impl UnixUnit {
    fn timestamp(&self, source: &str) -> Option<i64> {
        if matches!(self, Self::Milliseconds) {
            return source.parse().ok();
        }
        let (whole, fraction) = match source.split_once('.') {
            Some((whole, fraction))
                if (1..=3).contains(&fraction.len())
                    && fraction.bytes().all(|digit| digit.is_ascii_digit()) =>
            {
                let milliseconds =
                    fraction.parse::<i64>().ok()? * 10_i64.pow((3 - fraction.len()) as u32);
                (whole, milliseconds)
            }
            Some(_) => return None,
            None => (source, 0),
        };
        let whole_ms = whole.parse::<i64>().ok()?.checked_mul(SECOND)?;
        let sign = if source.starts_with('-') { -1 } else { 1 };
        whole_ms.checked_add(sign * fraction)
    }
}

impl Default for DateFormat<'_> {
    fn default() -> Self {
        Self(DatePattern::Calendar(CalendarFormat::default()))
    }
}

impl<'a> DateFormat<'a> {
    pub(super) fn parse(mut source: &'a str) -> Result<Self, &'static str> {
        const FORMAT_ERROR: &str = "Unsupported Gantt dateFormat";
        // The documented X/x units apply equally to explicit starts and ends.
        let unix = match source {
            "X" => Some(UnixUnit::Seconds),
            "x" => Some(UnixUnit::Milliseconds),
            _ => None,
        };
        if let Some(unit) = unix {
            return Ok(Self(DatePattern::Unix(unit)));
        }
        if source.starts_with(['H', 'h']) {
            return Ok(Self(DatePattern::Clock {
                date: None,
                clock: ClockFormat::parse(source).ok_or(FORMAT_ERROR)?,
                separator: "",
            }));
        }
        let date = CalendarFormat::parse(&mut source).ok_or(FORMAT_ERROR)?;
        if source.is_empty() {
            return Ok(Self(DatePattern::Calendar(date)));
        }
        let (separator, clock) = if let Some(clock) = source.strip_prefix("[T]") {
            ("T", clock)
        } else if source.starts_with([' ', 'T']) {
            source.split_at(1)
        } else {
            return Err(FORMAT_ERROR);
        };
        Ok(Self(DatePattern::Clock {
            date: Some(date),
            clock: ClockFormat::parse(clock).ok_or(FORMAT_ERROR)?,
            separator,
        }))
    }

    pub(super) fn has_clock(&self) -> bool {
        !matches!(self.0, DatePattern::Calendar(_))
    }

    pub(super) fn has_date(&self) -> bool {
        !matches!(self.0, DatePattern::Clock { date: None, .. })
    }

    pub(super) fn calendar_date(&self, mut source: &str) -> Option<i64> {
        let date = match &self.0 {
            DatePattern::Calendar(date)
            | DatePattern::Clock {
                date: Some(date), ..
            } => date,
            _ => return None,
        };
        let day = date.take_date(&mut source)?;
        source.is_empty().then_some(day)
    }

    pub(super) fn timestamp(&self, mut source: &str) -> Option<ParsedTime> {
        let (moment, absolute) = match &self.0 {
            DatePattern::Calendar(date) => {
                let day = date.take_date(&mut source)?;
                return source.is_empty().then_some(ParsedTime::Civil(day * DAY));
            }
            DatePattern::Clock {
                date,
                clock,
                separator,
            } => {
                // Use a fixed epoch date for clock-only input so repeated renders agree.
                let day = if let Some(date) = date {
                    date.take_date(&mut source)?
                } else {
                    0
                };
                let clock_time = clock.offset_from_midnight(source.strip_prefix(*separator)?)?;
                (day * DAY + clock_time, clock.has_offset())
            }
            DatePattern::Unix(unit) => (unit.timestamp(source)?, true),
        };
        (0..=9999)
            .contains(&civil_from_days(moment.div_euclid(DAY)).0)
            .then_some(if absolute {
                ParsedTime::Absolute(moment)
            } else {
                ParsedTime::Civil(moment)
            })
    }
}

pub(super) fn axis_label(format: &str, instant: i64, offset: i64) -> Option<String> {
    let local_time = instant + offset;
    let day = local_time.div_euclid(DAY);
    let (year, month, date) = civil_from_days(day);
    let month_name = MONTHS[(month - 1) as usize];
    let weekday_index = weekday(day);
    let weekday_name = WEEKDAYS[weekday_index as usize];
    let ordinal = day - days_from_civil(year, 1, 1);
    // The Thursday in an ISO week determines its week-based year.
    let thursday = day + 3 - weekday_index;
    let (iso_year, _, _) = civil_from_days(thursday);
    let iso_week = (thursday - days_from_civil(iso_year, 1, 1)) / 7 + 1;
    let clock = local_time.rem_euclid(DAY);
    let hour = clock / HOUR;
    let minute = clock % HOUR / MINUTE;
    let second = clock % MINUTE / SECOND;
    let millis = clock % SECOND;
    let hour12 = (hour + 11) % 12 + 1;
    let mut label = String::new();
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            label.push(c);
            continue;
        }
        let (padding, directive) = match chars.next()? {
            padding @ ('-' | '_' | '0') => (padding, chars.next()?),
            'e' => ('_', 'e'),
            directive => ('0', directive),
        };
        let (value, width) = match directive {
            'Y' => (year, 4),
            'y' => (year % 100, 2),
            'G' => (iso_year % 10_000, 4),
            'g' => (iso_year % 100, 2),
            'm' => (month, 2),
            'd' | 'e' => (date, 2),
            'j' => (ordinal + 1, 3),
            'q' => ((month + 2) / 3, 1),
            'H' => (hour, 2),
            'I' => (hour12, 2),
            'M' => (minute, 2),
            'S' => (second, 2),
            'L' => (millis, 3),
            'f' => (millis, 3),
            'Q' => (instant, 0),
            's' => (instant.div_euclid(SECOND), 0),
            'u' => (weekday_index + 1, 1),
            'w' => ((weekday_index + 1) % 7, 1),
            'U' => ((ordinal + 7 - (weekday_index + 1) % 7) / 7, 2),
            'V' => (iso_week, 2),
            'W' => ((ordinal + 7 - weekday_index) / 7, 2),
            _ => {
                match directive {
                    'p' => label.push_str(if hour < 12 { "AM" } else { "PM" }),
                    'X' => write!(label, "{hour:02}:{minute:02}:{second:02}").ok()?,
                    'Z' => {
                        let sign = if offset < 0 { '-' } else { '+' };
                        let minutes = offset.abs() / MINUTE;
                        write!(label, "{sign}{:02}{:02}", minutes / 60, minutes % 60).ok()?;
                    }
                    'b' => label.push_str(&month_name[..3]),
                    'B' => label.push_str(month_name),
                    'a' => label.push_str(&weekday_name[..3]),
                    'A' => label.push_str(weekday_name),
                    'c' => write!(
                        label,
                        "{} {} {date:2} {hour:02}:{minute:02}:{second:02} {year:04}",
                        &weekday_name[..3],
                        &month_name[..3]
                    )
                    .ok()?,
                    'x' => write!(label, "{month:02}/{date:02}/{year:04}").ok()?,
                    '%' => label.push('%'),
                    _ => return None,
                }
                continue;
            }
        };
        // Padding extends the magnitude. The minus sign has its own position.
        if value < 0 {
            label.push('-');
        }
        let magnitude = value.unsigned_abs();
        match padding {
            '0' => write!(label, "{magnitude:0width$}").ok()?,
            '_' => write!(label, "{magnitude:width$}").ok()?,
            _ => write!(label, "{magnitude}").ok()?,
        }
        // D3 pads the millisecond component before adding the remaining digits.
        if directive == 'f' {
            label.push_str("000");
        }
    }
    Some(label)
}
