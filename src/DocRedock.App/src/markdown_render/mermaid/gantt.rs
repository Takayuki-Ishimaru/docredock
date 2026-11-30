mod clock;
mod dates;
mod zone;

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use clock::{DAY, HOUR, MINUTE, SECOND};
use dates::{axis_label, weekday, weekday_index, DateFormat};
use zone::Zone;

const MAX_SOURCE_BYTES: usize = 32 * 1024;
const MAX_TASKS: usize = 512;
const MAX_SPAN_DAYS: i64 = 36500;
const MAX_SPAN: i64 = MAX_SPAN_DAYS * DAY;
const MAX_CANVAS_AREA: u64 = 16_000_000;
const LEFT: f64 = 170.0;
const RIGHT: f64 = 24.0;
const TOP: f64 = 58.0;
const BOTTOM: f64 = 44.0;
const ROW: f64 = 34.0;
const SECTION_ROW: f64 = 26.0;
const MIN_WIDTH: u32 = 360;
const MAX_WIDTH: u32 = 4000;
const MAX_TICKS: usize = 240;
const DEFAULT_AXIS_FORMAT: &str = "%Y-%m-%d";

#[derive(Default)]
struct Status {
    done: bool,
    active: bool,
    critical: bool,
    milestone: bool,
}

impl Status {
    fn set(&mut self, flag: &str) -> Result<(), &'static str> {
        let status = match flag {
            "done" => &mut self.done,
            "active" => &mut self.active,
            "crit" => &mut self.critical,
            "milestone" => &mut self.milestone,
            _ => return Err("Unknown Mermaid Gantt task tag"),
        };
        if std::mem::replace(status, true) || (self.done && self.active) {
            return Err("Conflicting Mermaid Gantt task tags");
        }
        Ok(())
    }
}

enum Start {
    Date(i64),
    After(Vec<String>),
    Previous,
}

enum End {
    Date { time: i64, manual: bool },
    Until(Vec<String>),
    Duration(Duration),
}

enum Duration {
    Elapsed(i64),
    Days(i64),
    Months(i64),
}

impl Duration {
    fn end_from(self, start: i64, zone: &Zone) -> Result<i64, &'static str> {
        match self {
            Self::Elapsed(milliseconds) => Ok(start + milliseconds),
            Self::Days(0) | Self::Months(0) => Ok(start),
            Self::Days(days) => zone.calendar_time(zone.wall(start)? + days * DAY),
            Self::Months(months) => {
                let wall = zone.wall(start)?;
                let (year, month, day) = civil_from_days(wall.div_euclid(DAY));
                let month_index = year * 12 + month - 1 + months;
                let year = month_index.div_euclid(12);
                let month = month_index.rem_euclid(12) + 1;
                let day = day.min(days_in_month(year, month));
                zone.calendar_time(days_from_civil(year, month, day) * DAY + wall.rem_euclid(DAY))
            }
        }
    }
}

#[derive(Default)]
struct Calendar {
    excluded: HashSet<i64>,
    included: HashSet<i64>,
    weekdays: u8,
    weekends: bool,
    friday_weekend: bool,
}

impl Calendar {
    fn exclude(&mut self, value: &str, format: &DateFormat<'_>) -> Result<(), &'static str> {
        let mut found = false;
        for token in value
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|part| !part.is_empty())
        {
            found = true;
            if token.eq_ignore_ascii_case("weekends") {
                self.weekends = true;
            } else if let Some(index) = weekday_index(token) {
                self.weekdays |= 1 << index;
            } else {
                add_calendar_date(&mut self.excluded, format, token)
                    .ok_or("Unsupported Gantt exclusion")?;
            }
        }
        if !found {
            return Err("Empty Gantt exclusion list");
        }
        Ok(())
    }

    fn include(&mut self, value: &str, format: &DateFormat<'_>) -> Result<(), &'static str> {
        let mut found = false;
        for token in value
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|part| !part.is_empty())
        {
            found = true;
            add_calendar_date(&mut self.included, format, token)
                .ok_or("Unsupported Gantt inclusion")?;
        }
        if !found {
            return Err("Empty Gantt inclusion list");
        }
        Ok(())
    }

    fn inactive(&self, day: i64) -> bool {
        let weekday = weekday(day);
        let weekend = if self.friday_weekend { [4, 5] } else { [5, 6] };
        !self.included.contains(&day)
            && (self.weekdays & (1 << weekday) != 0
                || self.weekends && weekend.contains(&weekday)
                || self.excluded.contains(&day))
    }

    fn adjust_end(
        &self,
        start: i64,
        mut end: i64,
        zone: &Zone,
        budget: &mut usize,
    ) -> Result<(i64, i64), &'static str> {
        if !self.weekends && self.weekdays == 0 && self.excluded.is_empty() {
            return Ok((end, end));
        }
        let mut render_end = end;
        let mut prior_inactive = false;
        // The scheduled end advances across exclusions. Keep the bar at the previous
        // boundary through each uninterrupted run of excluded dates.
        let mut cursor = zone.wall(start)? + DAY;
        let mut end_wall = zone.wall(end)?;
        let mut end_day = end_wall.div_euclid(DAY);
        while cursor.div_euclid(DAY) <= end_day {
            if zone.calendar_time(cursor)? > end {
                break;
            }
            if *budget == 0 || end - start > MAX_SPAN {
                return Err("Gantt working calendar exceeds its date limit");
            }
            *budget -= 1;
            let day = cursor.div_euclid(DAY);
            cursor += DAY;
            let inactive = self.inactive(day);
            // When a zone skips a whole date (e.g. a dateline change), that date
            // has no working time to extend. Ordinary short DST days still count.
            if inactive
                && zone.is_named()
                && zone.calendar_time((day + 1) * DAY)? == zone.calendar_time(day * DAY)?
            {
                continue;
            }
            if !prior_inactive {
                render_end = end;
            }
            prior_inactive = inactive;
            if inactive {
                end_wall += DAY;
                end = zone.calendar_time(end_wall)?;
                end_day = zone.wall(end)?.div_euclid(DAY);
            }
        }
        Ok((end, render_end))
    }
}

fn add_calendar_date(
    calendar: &mut HashSet<i64>,
    format: &DateFormat<'_>,
    source: &str,
) -> Option<()> {
    let custom = format.calendar_date(source);
    let iso = DateFormat::default().calendar_date(source);
    custom.or(iso)?;
    calendar.extend([custom, iso].into_iter().flatten());
    Some(())
}

struct Task {
    name: String,
    id: Option<String>,
    state: Status,
    start: i64,
    end: i64,
    render_end: i64,
    section: usize,
}

struct Pending {
    name: String,
    id: Option<String>,
    state: Status,
    start: Start,
    end: End,
    section: usize,
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_duration(text: &str) -> Option<Duration> {
    let unit_start = text.find(|c: char| c != '.' && !c.is_ascii_digit())?;
    let (number, unit) = text.split_at(unit_start);
    let (integer, fractional) = if let Some((integer, digits)) = number.split_once('.') {
        if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (
            integer.parse::<i64>().ok()?,
            (digits.parse::<i64>().ok()?, 10_i64.pow(digits.len() as u32)),
        )
    } else {
        (number.parse::<i64>().ok()?, (0, 1))
    };
    let (numerator, denominator) = fractional;
    let milliseconds = match unit {
        "M" | "y" => {
            // Calendar setters truncate fractional month and year increments.
            let months = integer.checked_mul(if unit == "y" { 12 } else { 1 })?;
            return (months <= MAX_SPAN_DAYS / 28).then_some(Duration::Months(months));
        }
        "d" | "w" => {
            let days = if unit == "w" { 7 } else { 1 };
            let fraction_days = (numerator * days + denominator / 2) / denominator;
            let days = integer.checked_mul(days)?.checked_add(fraction_days)?;
            return (days <= MAX_SPAN_DAYS).then_some(Duration::Days(days));
        }
        "h" | "m" | "s" | "ms" => {
            let factor = match unit {
                "h" => HOUR,
                "m" => MINUTE,
                "s" => SECOND,
                _ => 1,
            };
            integer
                .checked_mul(factor)?
                .checked_add(numerator * factor / denominator)?
        }
        _ => return None,
    };
    (milliseconds <= MAX_SPAN).then_some(Duration::Elapsed(milliseconds))
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn parse_task(
    rest: &str,
    section: usize,
    format: &DateFormat<'_>,
    zone: &Zone,
) -> Result<Pending, &'static str> {
    let (name, metadata) = rest.split_once(':').ok_or("Missing Gantt task metadata")?;
    let name = name.trim();
    if name.is_empty() {
        return Err("Gantt task name is empty");
    }
    let mut fields: Vec<_> = metadata.split(',').map(str::trim).collect();
    let mut state = Status::default();
    let count = fields
        .iter()
        .take_while(|&&word| matches!(word, "done" | "active" | "crit" | "milestone"))
        .count();
    for &flag in &fields[..count] {
        state.set(flag)?;
    }
    fields.drain(..count);
    if fields.iter().any(|field| field.is_empty()) {
        return Err("Empty Gantt task metadata field");
    }
    let (id, start, end) = match fields.as_slice() {
        [end] => (None, Start::Previous, boundary(end, format, zone)?),
        [start, end] => (
            None,
            start_at(start, format, zone)?,
            boundary(end, format, zone)?,
        ),
        [id, start, end] if valid_id(id) => (
            Some((*id).to_owned()),
            start_at(start, format, zone)?,
            boundary(end, format, zone)?,
        ),
        _ => return Err("Invalid Gantt metadata fields"),
    };
    Ok(Pending {
        name: name.to_owned(),
        id,
        state,
        start,
        end,
        section,
    })
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn references(value: &str) -> Result<Vec<String>, &'static str> {
    let ids: Vec<_> = value.split_ascii_whitespace().collect();
    if ids.is_empty() || !ids.iter().all(|id| valid_id(id)) {
        return Err("Invalid Gantt dependency IDs");
    }
    Ok(ids.into_iter().map(str::to_owned).collect())
}

fn start_at(value: &str, format: &DateFormat<'_>, zone: &Zone) -> Result<Start, &'static str> {
    if let Some(ids) = value.strip_prefix("after ") {
        Ok(Start::After(references(ids)?))
    } else {
        let time = format
            .timestamp(value)
            .ok_or("Gantt start needs a date or time matching dateFormat or after")?;
        zone.input(time).map(Start::Date)
    }
}

fn boundary(value: &str, format: &DateFormat<'_>, zone: &Zone) -> Result<End, &'static str> {
    if let Some(ids) = value.strip_prefix("until ") {
        Ok(End::Until(references(ids)?))
    } else if let Some(time) = format.timestamp(value) {
        // Mermaid treats an ISO date token as a manually fixed end even when dateFormat is custom.
        Ok(End::Date {
            time: zone.input(time)?,
            manual: DateFormat::default().calendar_date(value).is_some(),
        })
    } else {
        parse_duration(value)
            .map(End::Duration)
            .ok_or("Gantt end needs a date or time matching dateFormat, a duration, or until")
    }
}

fn dependency(
    refs: &[String],
    ids: &HashMap<String, usize>,
    tasks: &[Task],
    after: bool,
) -> Result<i64, &'static str> {
    let mut boundary = None;
    for id in refs {
        let &slot = ids.get(id).ok_or("Unknown Gantt dependency ID")?;
        let task = tasks
            .get(slot)
            .ok_or("Gantt dependency has not been resolved")?;
        boundary = Some(if after {
            boundary.map_or(task.end, |end: i64| end.max(task.end))
        } else {
            boundary.map_or(task.start, |start: i64| start.min(task.start))
        });
    }
    boundary.ok_or("Missing Gantt dependency")
}

#[derive(Clone, Copy)]
enum TickInterval {
    Clock { unit: i64, step: i64 },
    Days(i64),
    Weeks(i64),
    Months(i64),
}

impl TickInterval {
    fn parse(value: &str) -> Result<Self, &'static str> {
        const INTERVAL_ERROR: &str =
            "Gantt tickInterval needs a positive millisecond, second, minute, hour, day, week or month interval";
        let split = value.bytes().take_while(u8::is_ascii_digit).count();
        let count = value[..split]
            .parse()
            .ok()
            .filter(|n| (1..=MAX_SPAN).contains(n))
            .ok_or(INTERVAL_ERROR)?;
        let unit = match &value[split..] {
            "millisecond" => 1,
            "second" => SECOND,
            "minute" => MINUTE,
            "hour" => HOUR,
            "day" if count <= MAX_SPAN_DAYS => return Ok(Self::Days(count)),
            "week" if count <= MAX_SPAN_DAYS => return Ok(Self::Weeks(count)),
            "month" if count <= MAX_SPAN_DAYS => return Ok(Self::Months(count)),
            _ => return Err(INTERVAL_ERROR),
        };
        Ok(Self::Clock { unit, step: count })
    }

    fn automatic(span: i64) -> Self {
        let interval = (span / 6).max(1);
        for (unit, steps) in [
            (1, [1, 5, 10, 50, 100, 250, 500].as_slice()),
            (SECOND, [1, 5, 15, 30].as_slice()),
            (MINUTE, [1, 5, 15, 30].as_slice()),
            (HOUR, [1, 3, 6, 12].as_slice()),
        ] {
            if let Some(&step) = steps.iter().find(|&&step| step * unit >= interval) {
                return Self::Clock { unit, step };
            }
        }
        if interval <= DAY {
            Self::Days(1)
        } else if interval <= 7 * DAY {
            Self::Weeks(1)
        } else {
            Self::Months(1)
        }
    }

    fn zoned_at_or_after(
        self,
        mut start: i64,
        end: i64,
        week_start: i64,
        zone: &Zone,
        transition_budget: &mut usize,
    ) -> Result<Option<i64>, &'static str> {
        let zoned_calendar = zone.is_named() && !matches!(self, Self::Clock { .. });
        while start <= end {
            let (last, offset) = zone.segment(start, end)?;
            let wall = start + offset;
            if zoned_calendar && wall.rem_euclid(DAY) != 0 {
                let day = wall.div_euclid(DAY);
                // Midnight itself can be skipped. If this instant starts a
                // new local date, put its calendar tick at the actual start.
                if self.includes_day(day, week_start) && zone.wall(start - 1)?.div_euclid(DAY) < day
                {
                    return Ok(Some(start));
                }
            }
            if let Some(time) = self.at_or_after(wall, last + offset, week_start) {
                let instant = time - offset;
                if !zoned_calendar || zone.calendar_time(time)? == instant {
                    return Ok(Some(instant));
                }
                // A calendar boundary belongs to its first UTC occurrence,
                // even when the plot starts between two repeated midnights.
                if instant < last {
                    start = instant + 1;
                    continue;
                }
            }
            if last == end {
                break;
            }
            // A new offset can skip or repeat wall-clock ticks. Work in each
            // UTC segment so both occurrences of a repeated hour reach the axis.
            *transition_budget = transition_budget
                .checked_sub(1)
                .ok_or("Gantt axis exceeds its timezone transition limit")?;
            start = last + 1;
        }
        Ok(None)
    }

    fn at_or_after(self, start: i64, end: i64, week_start: i64) -> Option<i64> {
        if let Self::Clock { unit, step } = self {
            if unit == 1 {
                let time = align_up(start, step);
                return (time <= end).then_some(time);
            }
            // Clock intervals count from the start of the larger unit, e.g. 13-minute
            // ticks restart at :00 each hour. Jump straight to the next valid boundary.
            let cycle = if unit == HOUR { 24 } else { 60 };
            let time = align_up(start, unit);
            let field = time.div_euclid(unit).rem_euclid(cycle);
            let aligned = align_up(field, step).min(cycle);
            let time = time + (aligned - field) * unit;
            return (time <= end).then_some(time);
        }
        let first_day = align_up(start, DAY).div_euclid(DAY);
        (first_day..=end.div_euclid(DAY))
            .find(|&day| self.includes_day(day, week_start))
            .map(|day| day * DAY)
    }

    fn includes_day(self, day: i64, week_start: i64) -> bool {
        match self {
            Self::Days(step) => (civil_from_days(day).2 - 1) % step == 0,
            Self::Weeks(step) => {
                let first_week = (3 - week_start).rem_euclid(7);
                (day + first_week).rem_euclid(7 * step) == 0
            }
            Self::Months(step) => {
                let (_, month, date) = civil_from_days(day);
                date == 1 && (month - 1) % step == 0
            }
            Self::Clock { .. } => unreachable!(),
        }
    }
}

fn align_up(value: i64, unit: i64) -> i64 {
    value + (-value).rem_euclid(unit)
}

fn default_axis_format(
    start: i64,
    end: i64,
    span: i64,
    timed: bool,
    show_date: bool,
    ticks: &[i64],
) -> &'static str {
    if !timed {
        return DEFAULT_AXIS_FORMAT;
    }
    let needs_finer_labels = |unit| {
        span < unit
            || [start, end]
                .into_iter()
                .chain(ticks.iter().copied())
                .any(|time| time % unit != 0)
    };
    if needs_finer_labels(SECOND) {
        if show_date {
            "%Y-%m-%d %H:%M:%S.%L"
        } else {
            "%H:%M:%S.%L"
        }
    } else if needs_finer_labels(MINUTE) {
        if show_date {
            "%Y-%m-%d %H:%M:%S"
        } else {
            "%H:%M:%S"
        }
    } else if show_date {
        "%Y-%m-%d %H:%M"
    } else {
        "%H:%M"
    }
}

fn directive<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let suffix = line.strip_prefix(name)?;
    (suffix.is_empty() || suffix.starts_with(char::is_whitespace)).then(|| suffix.trim())
}

pub(super) fn render(source: &str) -> Result<super::Diagram, &'static str> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("Mermaid source exceeds the diagram size limit");
    }
    let body = source.trim();
    let first = body
        .split_once('\n')
        .map_or(body, |line| line.0)
        .trim()
        .trim_end_matches(';');
    if first != "gantt" {
        return Err("Not a Gantt diagram");
    }
    let lines = body.lines().skip(1).map(str::trim);
    let date_format = lines
        .clone()
        .filter_map(|line| directive(line, "dateFormat"))
        .try_fold(DateFormat::default(), |_, value| DateFormat::parse(value))?;
    let zone = lines
        .clone()
        .filter_map(|line| directive(line, "timezone"))
        .try_fold(Zone::default(), |prior, name| {
            if prior.is_named() {
                return Err("Duplicate Gantt timezone directive");
            }
            Zone::parse(name)
        })?;
    if zone.is_named() && !date_format.has_date() {
        return Err("Gantt timezone requires dates or Unix timestamps");
    }
    let mut title: Option<String> = None;
    let mut sections = vec![String::new()];
    let mut inclusive = false;
    let mut calendar = Calendar::default();
    let mut axis_format = None;
    let mut tick_interval = None;
    let mut week_start = 6;
    let mut pending: Vec<Pending> = Vec::new();
    let mut seen_ids: HashMap<String, usize> = HashMap::new();
    for line in lines {
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if line == "todayMarker off"
            || directive(line, "dateFormat").is_some()
            || directive(line, "timezone").is_some()
        {
            continue;
        }
        if line == "inclusiveEndDates" {
            inclusive = true;
            continue;
        }
        if let Some(value) = directive(line, "excludes") {
            if !date_format.has_date() {
                return Err("Gantt exclusions require dated tasks");
            }
            calendar.exclude(value, &date_format)?;
            continue;
        }
        if let Some(value) = directive(line, "includes") {
            if !date_format.has_date() {
                return Err("Gantt inclusions require dated tasks");
            }
            calendar.include(value, &date_format)?;
            continue;
        }
        if let Some(value) = line.strip_prefix("weekend ") {
            calendar.friday_weekend = match value.trim() {
                "friday" => true,
                "saturday" => false,
                _ => return Err("Unsupported Gantt weekend start"),
            };
            continue;
        }
        if let Some(value) = line.strip_prefix("title ") {
            let value = value.trim();
            if value.is_empty() {
                return Err("Gantt title is empty");
            }
            title = Some(value.to_string());
        } else if let Some(value) = line.strip_prefix("section ") {
            let value = value.trim();
            if value.is_empty() {
                return Err("Gantt section name is empty");
            }
            sections.push(value.to_string());
        } else if let Some(value) = directive(line, "axisFormat") {
            if value.is_empty() || value.len() > 128 || axis_label(value, 0, 0).is_none() {
                return Err("Unsupported Gantt axisFormat");
            }
            axis_format = Some(value);
        } else if let Some(value) = directive(line, "tickInterval") {
            tick_interval = Some(TickInterval::parse(value)?);
        } else if let Some(value) = directive(line, "weekday") {
            week_start = weekday_index(value).ok_or("Unknown Gantt axis weekday")?;
        } else if line.starts_with("click")
            || line.starts_with("excludes")
            || line.starts_with("useWidth")
            || line.starts_with("topAxis")
            || line.starts_with("accTitle")
            || line.starts_with("accDescr")
            || line.starts_with("%%{")
        {
            return Err("Unsupported Gantt directive");
        } else {
            let task = parse_task(line, sections.len() - 1, &date_format, &zone)?;
            if let Some(id) = &task.id {
                if seen_ids.insert(id.clone(), pending.len()).is_some() {
                    return Err("Duplicate Mermaid Gantt task ID");
                }
            }
            pending.push(task);
        }
    }
    if pending.is_empty() {
        return Err("Gantt diagram has no tasks");
    }
    if pending.len() > MAX_TASKS {
        return Err("Gantt diagram exceeds the task limit");
    }
    let mut tasks: Vec<Task> = Vec::with_capacity(pending.len());
    let mut calendar_budget = 500_000;
    let mut timed =
        date_format.has_clock() || matches!(tick_interval, Some(TickInterval::Clock { .. }));
    for item in pending {
        let start = match item.start {
            Start::Date(time) => time,
            Start::After(refs) => dependency(&refs, &seen_ids, &tasks, true)?,
            Start::Previous => {
                tasks
                    .last()
                    .ok_or("First Gantt task needs an explicit start")?
                    .end
            }
        };
        let (planned_end, manual) = match item.end {
            End::Date { time, manual } => {
                let days = Duration::Days(i64::from(inclusive));
                (days.end_from(time, &zone)?, manual)
            }
            End::Until(refs) => (dependency(&refs, &seen_ids, &tasks, false)?, false),
            End::Duration(duration) => (duration.end_from(start, &zone)?, false),
        };
        let (end, render_end) = if manual {
            (planned_end, planned_end)
        } else {
            calendar.adjust_end(start, planned_end, &zone, &mut calendar_budget)?
        };
        if end < start || !(0..=9999).contains(&civil_from_days(end.div_euclid(DAY)).0) {
            return Err("Gantt task end is outside the valid date range");
        }
        if end - start > MAX_SPAN {
            return Err("Gantt task spans too many days");
        }
        for wall in [zone.wall(start)?, zone.wall(end)?] {
            if !(0..=9999).contains(&civil_from_days(wall.div_euclid(DAY)).0) {
                return Err("Gantt local time is outside the valid date range");
            }
            timed |= wall % DAY != 0;
        }
        tasks.push(Task {
            name: item.name,
            id: item.id,
            state: item.state,
            start,
            end,
            render_end,
            section: item.section,
        });
    }
    let min_start = tasks.iter().map(|task| task.start).min().unwrap();
    let max_end = tasks.iter().map(|task| task.end).max().unwrap();
    let elapsed = max_end - min_start;
    let span = elapsed.max(if timed || zone.is_named() { 1 } else { DAY });
    if span > MAX_SPAN {
        return Err("Gantt date range is too wide");
    }
    let interval = tick_interval.unwrap_or_else(|| {
        if timed {
            TickInterval::automatic(span)
        } else {
            TickInterval::Months(1)
        }
    });
    let mut ticks = Vec::new();
    let mut next = min_start;
    let mut transition_budget = 1024;
    while let Some(time) =
        interval.zoned_at_or_after(next, max_end, week_start, &zone, &mut transition_budget)?
    {
        next = time + 1;
        if ticks.len() == MAX_TICKS {
            if tick_interval.is_some() {
                return Err("Gantt axis exceeds its tick limit");
            }
            break;
        }
        ticks.push(time);
    }
    let wall_start = zone.wall(min_start)?;
    let wall_end = zone.wall(max_end)?;
    let make_default_format = |show_date, local_ticks: &[i64]| {
        let format =
            default_axis_format(wall_start, wall_end, elapsed, timed, show_date, local_ticks);
        if timed && zone.is_named() {
            Cow::Owned(format!("{format} %Z"))
        } else {
            Cow::Borrowed(format)
        }
    };
    let (tick_format, edge_format) = if let Some(format) = axis_format {
        (Cow::Borrowed(format), Cow::Borrowed(format))
    } else {
        let local_ticks = ticks
            .iter()
            .map(|&time| zone.wall(time))
            .collect::<Result<Vec<_>, _>>()?;
        let show_date =
            date_format.has_date() && wall_start.div_euclid(DAY) != wall_end.div_euclid(DAY);
        (
            make_default_format(show_date, &local_ticks),
            make_default_format(date_format.has_date(), &[]),
        )
    };
    let span_days = span as f64 / DAY as f64;
    let mut width = (LEFT + RIGHT + span_days * 14.0).ceil() as u32;
    width = width.clamp(if timed { 640 } else { MIN_WIDTH }, MAX_WIDTH);
    let mut rows = 0.0;
    for index in 0..tasks.len() {
        if index == 0 || tasks[index].section != tasks[index - 1].section {
            rows += SECTION_ROW;
        }
        rows += ROW;
    }
    let height = (TOP + rows + BOTTOM).ceil() as u32;
    if u64::from(width) * u64::from(height) > MAX_CANVAS_AREA {
        return Err("Gantt diagram exceeds the canvas size limit");
    }
    let plot = (width as f64) - LEFT - RIGHT;
    let scale = plot / span as f64;
    let x_of = |time: i64| LEFT + ((time - min_start) as f64) * scale;
    let mut svg = String::new();
    let timezone_attr = zone.name().map_or_else(String::new, |name| {
        format!(" data-timezone=\"{}\"", escape(name))
    });
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" data-mermaid-kind=\"gantt\"{timezone_attr} role=\"img\" font-family=\"sans-serif\">"
    ));
    svg.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" fill=\"#ffffff\"/>"
    ));
    let mut segment_start = min_start;
    let mut shading_budget = 1024;
    while segment_start < max_end {
        shading_budget = usize::checked_sub(shading_budget, 1)
            .ok_or("Gantt calendar exceeds its timezone transition limit")?;
        let (last, offset) = zone.segment(segment_start, max_end - 1)?;
        let range_start = segment_start + offset;
        let range_end = last + 1 + offset;
        let mut date = range_start.div_euclid(DAY);
        let last_day = align_up(range_end, DAY).div_euclid(DAY);
        while date < last_day {
            if !calendar.inactive(date) {
                date += 1;
                continue;
            }
            let start = (date * DAY).max(range_start) - offset;
            date += 1;
            while date < last_day && calendar.inactive(date) {
                date += 1;
            }
            let end = (date * DAY).min(range_end) - offset;
            svg.push_str(&format!(
                "<rect data-excluded=\"true\" x=\"{:.1}\" y=\"{TOP}\" width=\"{:.1}\" height=\"{rows:.1}\" fill=\"#f1f5f9\"/>",
                x_of(start), x_of(end) - x_of(start)
            ));
        }
        segment_start = last + 1;
    }
    if let Some(text) = &title {
        svg.push_str(&format!(
            "<text x=\"{LEFT}\" y=\"26\" font-size=\"18\" font-weight=\"bold\" fill=\"#333333\">{}</text>",
            escape(text)
        ));
    }
    let axis_y = TOP + rows + 12.0;
    let label = |format: &str, time| {
        axis_label(format, time, zone.offset(time)?).ok_or("Unsupported Gantt axisFormat")
    };
    for tick in ticks {
        let x = x_of(tick);
        let day = zone.wall(tick)?.div_euclid(DAY);
        let time = if timed || zone.is_named() {
            format!(" data-tick-ms=\"{tick}\"")
        } else {
            String::new()
        };
        svg.push_str(&format!(
            "<line data-tick-day=\"{day}\"{time} x1=\"{x:.1}\" y1=\"{TOP}\" x2=\"{x:.1}\" y2=\"{:.1}\" stroke=\"#dddddd\"/>",
            axis_y
        ));
        svg.push_str(&format!(
            "<text x=\"{x:.1}\" y=\"{:.1}\" font-size=\"10\" text-anchor=\"middle\" fill=\"#666666\" xml:space=\"preserve\">{}</text>",
            axis_y + 14.0,
            escape(&label(&tick_format, tick)?)
        ));
    }
    svg.push_str(&format!(
        "<text x=\"{LEFT}\" y=\"{:.1}\" font-size=\"11\" fill=\"#555555\" xml:space=\"preserve\">{}</text>",
        axis_y + 30.0,
        escape(&label(&edge_format, min_start)?)
    ));
    svg.push_str(&format!(
        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"end\" fill=\"#555555\" xml:space=\"preserve\">{}</text>",
        LEFT + plot,
        axis_y + 30.0,
        escape(&label(&edge_format, max_end)?)
    ));
    let mut y = TOP;
    let mut last_section = usize::MAX;
    for task in &tasks {
        if task.section != last_section {
            last_section = task.section;
            y += SECTION_ROW;
            let name = sections.get(task.section).map(String::as_str).unwrap_or("");
            svg.push_str(&format!(
                "<text x=\"12\" y=\"{:.1}\" font-size=\"13\" font-weight=\"bold\" fill=\"#222222\">{}</text>",
                y - 8.0,
                escape(name)
            ));
        }
        let center = y + ROW / 2.0;
        svg.push_str(&format!(
            "<text x=\"12\" y=\"{:.1}\" font-size=\"12\" fill=\"#333333\">{}</text>",
            center + 4.0,
            escape(&task.name)
        ));
        let start_x = x_of(task.start);
        let end_x = x_of(task.end);
        let id_attr = match &task.id {
            Some(id) => format!(" data-task=\"{}\"", escape(id)),
            None => String::new(),
        };
        let mut data = format!(
            " data-start-day=\"{}\" data-end-day=\"{}\" data-render-end-day=\"{}\"",
            zone.wall(task.start)?.div_euclid(DAY),
            zone.wall(task.end)?.div_euclid(DAY),
            zone.wall(task.render_end)?.div_euclid(DAY)
        );
        if timed || zone.is_named() {
            use std::fmt::Write as _;
            write!(
                data,
                " data-start-ms=\"{}\" data-end-ms=\"{}\" data-render-end-ms=\"{}\"",
                task.start, task.end, task.render_end
            )
            .expect("writing to a string is infallible");
        }
        let status = &task.state;
        let (state, fill) = if status.done {
            ("done", "#a0a0a0")
        } else if status.active {
            ("active", "#2484c1")
        } else {
            ("todo", "#b8cce6")
        };
        let (stroke, critical) = if status.critical {
            ("#cc4b48", " critical")
        } else {
            ("#5c6670", "")
        };
        if status.milestone {
            let cx = (start_x + end_x) / 2.0;
            svg.push_str(&format!(
                    "<g class=\"milestone {state}{critical}\"{id_attr}{data}><polygon points=\"{cx:.1},{:.1} {:.1},{:.1} {cx:.1},{:.1} {:.1},{:.1}\" fill=\"{fill}\" stroke=\"{stroke}\"/></g>",
                    center - 7.0,
                    cx + 7.0,
                    center,
                    center + 7.0,
                    cx - 7.0,
                    center,
                ));
        } else {
            let w = (x_of(task.render_end) - start_x).max(2.0);
            svg.push_str(&format!(
                    "<g class=\"task {state}{critical}\"{id_attr}{data}><rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"16\" rx=\"2\" fill=\"{fill}\" stroke=\"{stroke}\"/></g>",
                    start_x,
                    center - 8.0,
                    w,
                ));
        }
        y += ROW;
    }
    svg.push_str("</svg>");
    Ok(super::Diagram { svg, width, height })
}
