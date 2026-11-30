//! Locale-neutral subset of Excel's date, time and exponent display formats.

pub(crate) struct NumberFormat(&'static str);

pub(crate) fn parse(id: u32, custom: Option<&str>) -> Option<NumberFormat> {
    let pattern = if let Some(custom) = custom {
        match custom {
            "yyyy-mm-dd" => "yyyy-mm-dd",
            "yyyy/mm/dd" => "yyyy/mm/dd",
            "dd/mm/yyyy" => "dd/mm/yyyy",
            "m/d/yy" => "m/d/yy",
            "hh:mm" => "hh:mm",
            "hh:mm:ss" => "hh:mm:ss",
            "yyyy-mm-dd hh:mm:ss" => "yyyy-mm-dd hh:mm:ss",
            "[h]:mm:ss" => "[h]:mm:ss",
            "0.00E+00" => "0.00E+00",
            _ => return None,
        }
    } else {
        match id {
            11 => "0.00E+00",
            14 => "m/d/yy",
            15 => "d-mmm-yy",
            16 => "d-mmm",
            17 => "mmm-yy",
            18 => "h:mm AM/PM",
            19 => "h:mm:ss AM/PM",
            20 => "h:mm",
            21 => "h:mm:ss",
            22 => "m/d/yy h:mm",
            45 => "mm:ss",
            46 => "[h]:mm:ss",
            47 => "mmss.0",
            _ => return None,
        }
    };
    Some(NumberFormat(pattern))
}

impl NumberFormat {
    pub(crate) fn render(&self, raw: &str, date_1904: bool) -> Option<String> {
        let serial: f64 = raw.trim().parse().ok()?;
        if !serial.is_finite() {
            return None;
        }
        if self.0 == "0.00E+00" {
            let scientific = format!("{serial:.2E}");
            let (value, power) = scientific.split_once('E')?;
            let power: i32 = power.parse().ok()?;
            return Some(format!("{value}E{power:+03}"));
        }
        if !(0.0..2_958_466.0).contains(&serial) {
            return None;
        }

        let mut ticks = (serial.floor() as u64) * 864_000;
        let fraction = serial.fract();
        let precision: u32 = if self.0 == "mmss.0" {
            1
        } else if self.0.contains("ss") {
            10
        } else if self.0.contains(':') {
            600
        } else {
            0
        };
        if precision != 0 {
            ticks +=
                (fraction * 864_000.0 / f64::from(precision)).round() as u64 * u64::from(precision);
        }
        let total_hours = ticks / 36_000;
        let h = total_hours % 24;
        let mm = ticks / 600 % 60;
        let ss = ticks / 10 % 60;
        let half_day = if h < 12 { "AM" } else { "PM" };
        let h12 = if h % 12 == 0 { 12 } else { h % 12 };
        let time = match self.0 {
            "h:mm AM/PM" => format!("{h12}:{mm:02} {half_day}"),
            "h:mm:ss AM/PM" => format!("{h12}:{mm:02}:{ss:02} {half_day}"),
            "h:mm" => format!("{h}:{mm:02}"),
            "h:mm:ss" => format!("{h}:{mm:02}:{ss:02}"),
            "hh:mm" => format!("{h:02}:{mm:02}"),
            "hh:mm:ss" => format!("{h:02}:{mm:02}:{ss:02}"),
            "mm:ss" => format!("{mm:02}:{ss:02}"),
            "[h]:mm:ss" => format!("{total_hours}:{mm:02}:{ss:02}"),
            "mmss.0" => format!("{mm:02}{ss:02}.{}", ticks % 10),
            date => {
                let (y, m, d) = calendar_date((ticks / 864_000) as u32, date_1904)?;
                let yy = y % 100;
                const MONTHS: [&str; 12] = [
                    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov",
                    "Dec",
                ];
                let mmm = MONTHS[(m - 1) as usize];
                match date {
                    "m/d/yy" => format!("{m}/{d}/{yy:02}"),
                    "d-mmm-yy" => format!("{d}-{mmm}-{yy:02}"),
                    "d-mmm" => format!("{d}-{mmm}"),
                    "mmm-yy" => format!("{mmm}-{yy:02}"),
                    "m/d/yy h:mm" => format!("{m}/{d}/{yy:02} {h}:{mm:02}"),
                    "yyyy-mm-dd" => format!("{y:04}-{m:02}-{d:02}"),
                    "yyyy/mm/dd" => format!("{y:04}/{m:02}/{d:02}"),
                    "dd/mm/yyyy" => format!("{d:02}/{m:02}/{y:04}"),
                    "yyyy-mm-dd hh:mm:ss" => format!("{y:04}-{m:02}-{d:02} {h:02}:{mm:02}:{ss:02}"),
                    _ => return None,
                }
            }
        };
        Some(time)
    }
}

fn leap(year: u32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn calendar_date(serial: u32, date_1904: bool) -> Option<(u32, u32, u32)> {
    let (start, days) = if date_1904 {
        (1904, serial)
    } else {
        match serial {
            0 => return Some((1900, 1, 0)),
            60 => return Some((1900, 2, 29)),
            _ => (1900, serial - if serial > 60 { 2 } else { 1 }),
        }
    };
    let mut year = start + days / 146_097 * 400;
    let mut days = days % 146_097;
    while year <= 9999 {
        let length = 365 + u32::from(leap(year));
        if days < length {
            let months = [
                31,
                28 + u32::from(leap(year)),
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ];
            for (month, length) in months.into_iter().enumerate() {
                if days < length {
                    return Some((year, month as u32 + 1, days + 1));
                }
                days -= length;
            }
        }
        days -= length;
        year += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(id: u32, custom: Option<&str>, value: &str, mac: bool) -> Option<String> {
        parse(id, custom)?.render(value, mac)
    }

    #[test]
    fn two_date_systems_and_excel_leap_day() {
        for (value, expected) in [
            ("59", "1900-02-28"),
            ("60", "1900-02-29"),
            ("61", "1900-03-01"),
            ("2958465", "9999-12-31"),
        ] {
            assert_eq!(
                show(164, Some("yyyy-mm-dd"), value, false).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            show(164, Some("dd/mm/yyyy"), "0", true).as_deref(),
            Some("01/01/1904")
        );
        assert_eq!(show(14, None, "2958465", true), None);
        assert_eq!(show(14, None, "-1", false), None);
    }

    #[test]
    fn clock_rollover_elapsed_and_scientific_formats() {
        assert_eq!(
            show(22, None, "61.99999", false).as_deref(),
            Some("3/2/00 0:00")
        );
        assert_eq!(show(46, None, "1.5", false).as_deref(), Some("36:00:00"));
        assert_eq!(show(19, None, "0.5", false).as_deref(), Some("12:00:00 PM"));
        assert_eq!(
            show(11, None, "-0.001234", false).as_deref(),
            Some("-1.23E-03")
        );
        assert_eq!(show(11, None, "NaN", false), None);
        assert!(parse(14, Some("[<1]yyyy-mm-dd")).is_none());
    }
}
