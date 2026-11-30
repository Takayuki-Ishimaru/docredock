pub(super) const SECOND: i64 = 1_000;
pub(super) const MINUTE: i64 = 60 * SECOND;
pub(super) const HOUR: i64 = 60 * MINUTE;
pub(super) const DAY: i64 = 24 * HOUR;

#[derive(Clone, Copy)]
enum Field {
    Hour24(usize),
    Hour12(usize),
    Minute(usize),
    Second(usize),
    Fraction(usize),
    Meridiem(bool),
    Offset(bool),
}

impl Field {
    fn parse_format(source: &mut &str) -> Option<Self> {
        let token = *source.as_bytes().first()?;
        let count = source.bytes().take_while(|&byte| byte == token).count();
        let field = match (token, count) {
            (b'H', 1..=2) => Self::Hour24(count),
            (b'h', 1..=2) => Self::Hour12(count),
            (b'm', 1..=2) => Self::Minute(count),
            (b's', 1..=2) => Self::Second(count),
            (b'S', 1..=3) => Self::Fraction(count),
            (b'a' | b'A', 1) => Self::Meridiem(token == b'A'),
            (b'Z', 1..=2) => Self::Offset(count == 1),
            _ => return None,
        };
        *source = &source[count..];
        Some(field)
    }

    fn index(self) -> usize {
        match self {
            Self::Hour24(_) | Self::Hour12(_) => 0,
            Self::Minute(_) => 1,
            Self::Second(_) => 2,
            Self::Fraction(_) => 3,
            Self::Meridiem(_) => 4,
            Self::Offset(_) => 5,
        }
    }

    fn parse(self, source: &mut &str) -> Option<i64> {
        match self {
            Self::Hour24(width)
            | Self::Hour12(width)
            | Self::Minute(width)
            | Self::Second(width) => number(source, width, width == 1),
            Self::Fraction(width) => {
                Some(number(source, width, false)? * 10_i64.pow((3 - width) as u32))
            }
            Self::Meridiem(uppercase) => {
                let (am, pm) = if uppercase {
                    ("AM", "PM")
                } else {
                    ("am", "pm")
                };
                if let Some(rest) = source.strip_prefix(am) {
                    *source = rest;
                    Some(0)
                } else {
                    *source = source.strip_prefix(pm)?;
                    Some(1)
                }
            }
            Self::Offset(colon) => offset_minutes(source, colon),
        }
    }
}

pub(super) struct ClockFormat<'a> {
    fields: Vec<(&'a str, Field)>,
}

impl<'a> ClockFormat<'a> {
    pub(super) fn parse(mut format: &'a str) -> Option<Self> {
        let hour = Field::parse_format(&mut format)?;
        if hour.index() != 0 {
            return None;
        }
        let mut fields = vec![("", hour)];
        let mut seen = [false; 6];
        let mut previous = 0;
        while !format.is_empty() {
            let literal = format.trim_start_matches([':', '.', ' ']);
            let separator = &format[..format.len() - literal.len()];
            format = literal;
            let field = Field::parse_format(&mut format)?;
            let index = field.index();
            if index <= previous {
                return None;
            }
            seen[index] = true;
            fields.push((separator, field));
            previous = index;
        }
        if seen[2] && !seen[1] || seen[3] && !seen[2] || seen[4] != matches!(hour, Field::Hour12(_))
        {
            return None;
        }
        Some(Self { fields })
    }

    pub(super) fn has_offset(&self) -> bool {
        matches!(self.fields.last(), Some((_, Field::Offset(_))))
    }

    pub(super) fn offset_from_midnight(&self, mut source: &str) -> Option<i64> {
        let mut values = [0; 6];
        for &(separator, field) in &self.fields {
            source = source.strip_prefix(separator)?;
            values[field.index()] = field.parse(&mut source)?;
        }
        let [hour, minute, second, millis, evening, offset] = values;
        if !source.is_empty() || minute > 59 || second > 59 {
            return None;
        }
        let hour = match self.fields.first()?.1 {
            Field::Hour24(_) if hour < 24 => hour,
            Field::Hour12(_) if (1..=12).contains(&hour) => hour % 12 + evening * 12,
            _ => return None,
        };
        Some(hour * HOUR + (minute - offset) * MINUTE + second * SECOND + millis)
    }
}

fn number(source: &mut &str, width: usize, variable: bool) -> Option<i64> {
    let width = if variable {
        source
            .bytes()
            .take(2)
            .take_while(u8::is_ascii_digit)
            .count()
    } else {
        width
    };
    let text = source.get(..width)?;
    if !text.bytes().all(|byte| byte.is_ascii_digit())
        || variable && width > 1 && text.starts_with('0')
    {
        return None;
    }
    let value = text.parse().ok()?;
    *source = &source[width..];
    Some(value)
}

fn offset_minutes(source: &mut &str, colon: bool) -> Option<i64> {
    if let Some(rest) = source.strip_prefix('Z') {
        *source = rest;
        return Some(0);
    }
    let sign = match source.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    *source = &source[1..];
    let hours = number(source, 2, false)?;
    if colon {
        *source = source.strip_prefix(':')?;
    }
    let minutes = number(source, 2, false)?;
    (hours <= 23 && minutes <= 59).then_some(sign * (hours * 60 + minutes))
}
