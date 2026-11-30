use std::ops::{Range, RangeInclusive};

use super::column_number;

const MAX_DEPTH: usize = 32;
const MAX_RANGE_CELLS: u64 = 1_048_576;
pub(super) const MAX_INDIRECT_TEXT: usize = 255;

pub(super) fn validate(text: &str) -> bool {
    validate_sheets(text, |_| true)
}

pub(super) fn validate_sheets(text: &str, sheet_exists: impl Fn(&str) -> bool) -> bool {
    parse(text, sheet_exists, |_, _, _| false, None, None).is_some()
}

pub(super) struct Reference {
    pub name: Option<String>,
    pub whole: Range<usize>,
    pub first: Range<usize>,
    pub last: Option<Range<usize>>,
    pub kind: ReferenceKind,
    pub reads_reference_text: bool,
}

pub(super) struct TextTarget {
    pub sheet: Option<String>,
    pub rows: RangeInclusive<usize>,
    pub columns: RangeInclusive<usize>,
}

pub(super) fn text_target(text: &str, sheet_exists: impl Fn(&str) -> bool) -> Option<TextTarget> {
    if text.is_empty() || text.len() > MAX_INDIRECT_TEXT || text.trim() != text {
        return None;
    }
    let mut parser = Parser {
        text,
        offset: 0,
        sheet_exists,
        resolve_name: |_: Option<&str>, _: &str, _: Option<Selector<'_>>| false,
        references: Some(Vec::new()),
        table: None,
    };
    let first = parser.range_start()?;
    let last = if parser.offset == text.len() && first.kind == ReferenceKind::Cells {
        first.coordinate
    } else {
        if !parser.take(b':') {
            return None;
        }
        let last = parser.coordinate(first.kind)?;
        if parser.offset != text.len()
            || (first.kind == ReferenceKind::Cells && !valid_range(first.coordinate, last))
        {
            return None;
        }
        last
    };
    let (left, top) = first.coordinate;
    let (right, bottom) = last;
    let rows = if first.kind == ReferenceKind::Columns {
        1..=1_048_576
    } else {
        top.min(bottom) as usize..=top.max(bottom) as usize
    };
    let columns = if first.kind == ReferenceKind::Rows {
        1..=16_384
    } else {
        left.min(right)..=left.max(right)
    };
    Some(TextTarget {
        sheet: first.name,
        rows,
        columns,
    })
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ReferenceKind {
    Cells,
    Rows,
    Columns,
}

#[derive(Clone, Copy)]
pub(super) enum Selector<'a> {
    Item(&'a str),
    Column(&'a str),
    Columns(&'a str, &'a str),
    RowColumn(&'a str),
    RowColumns(&'a str, &'a str),
}

impl Selector<'_> {
    pub(super) fn uses_current_row(self) -> bool {
        match self {
            Self::Item(item) => item.eq_ignore_ascii_case("#This Row"),
            Self::RowColumn(_) | Self::RowColumns(_, _) => true,
            _ => false,
        }
    }
}

pub(super) fn references(
    text: &str,
    table: Option<&str>,
    sheet_exists: impl Fn(&str) -> bool,
    resolve_name: impl FnMut(Option<&str>, &str, Option<Selector<'_>>) -> bool,
) -> Option<Vec<Reference>> {
    parse(text, sheet_exists, resolve_name, Some(Vec::new()), table)?
}

fn parse(
    text: &str,
    sheet_exists: impl Fn(&str) -> bool,
    resolve_name: impl FnMut(Option<&str>, &str, Option<Selector<'_>>) -> bool,
    references: Option<Vec<Reference>>,
    table: Option<&str>,
) -> Option<Option<Vec<Reference>>> {
    if text.is_empty() || text.len() > 8192 || text.trim() != text {
        return None;
    }
    let structural = references.is_some();
    let mut parser = Parser {
        text,
        offset: 0,
        sheet_exists,
        resolve_name,
        references,
        table,
    };
    (parser.expression(0, structural) && parser.offset == text.len()).then_some(parser.references)
}

struct ParsedReference {
    name: Option<String>,
    start: usize,
    address: Range<usize>,
    coordinate: (usize, u32),
    kind: ReferenceKind,
}

struct Parser<'a, 't, F, G> {
    text: &'a str,
    offset: usize,
    sheet_exists: F,
    resolve_name: G,
    references: Option<Vec<Reference>>,
    table: Option<&'t str>,
}

impl<'a, F: Fn(&str) -> bool, G: FnMut(Option<&str>, &str, Option<Selector<'_>>) -> bool>
    Parser<'a, '_, F, G>
{
    fn peek(&mut self) -> Option<u8> {
        self.offset += self.rest().bytes().take_while(|&byte| byte == b' ').count();
        self.rest().as_bytes().first().copied()
    }

    fn rest(&self) -> &str {
        &self.text[self.offset..]
    }

    fn take(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.offset += 1;
            true
        } else {
            false
        }
    }

    fn digits(&mut self) -> &str {
        let start = self.offset;
        self.offset += self.rest().bytes().take_while(u8::is_ascii_digit).count();
        &self.text[start..self.offset]
    }

    fn expression(&mut self, depth: usize, range: bool) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        if range {
            let original = self.offset;
            if let Some(first) = self.range_start() {
                if self.take(b':') {
                    self.peek();
                    let start = self.offset;
                    if let Some(last) = self.coordinate(first.kind) {
                        if first.kind == ReferenceKind::Cells
                            && !valid_range(first.coordinate, last)
                        {
                            return false;
                        }
                        self.record(first, Some(start..self.offset), false);
                        return true;
                    }
                    self.offset = start;
                    if first.kind != ReferenceKind::Cells || self.references.is_none() {
                        return false;
                    }
                    self.record(first, None, false);
                    return self.range_endpoint(depth + 1);
                }
            }
            self.offset = original;
        }
        if !self.operand(depth) {
            return false;
        }
        while matches!(self.peek(), Some(b'+' | b'-' | b'*' | b'/' | b'^')) {
            self.offset += 1;
            if !self.operand(depth) {
                return false;
            }
        }
        true
    }

    fn operand(&mut self, depth: usize) -> bool {
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.offset += 1;
        }
        let valid = match self.peek() {
            Some(b'(') => {
                self.offset += 1;
                self.expression(depth + 1, self.references.is_some()) && self.take(b')')
            }
            Some(b'0'..=b'9' | b'.') => self.number(),
            Some(b'A'..=b'Z' | b'a'..=b'z') => {
                let start = self.offset;
                let letters = self
                    .rest()
                    .bytes()
                    .take_while(u8::is_ascii_alphabetic)
                    .count();
                self.offset += letters;
                let name = self.text[start..self.offset].to_ascii_uppercase();
                if self.take(b'(') {
                    self.function(&name, depth + 1)
                } else {
                    self.offset = start;
                    self.point_reference()
                }
            }
            Some(b'$' | b'\'' | b'_' | b'\\' | b'[' | 0x80..=0xFF) => self.point_reference(),
            Some(b'#') if self.references.is_some() && self.rest().starts_with("#REF!") => {
                self.offset += "#REF!".len();
                true
            }
            _ => false,
        };
        valid && {
            self.take(b'%');
            true
        }
    }

    fn point_reference(&mut self) -> bool {
        let start = self.offset;
        if let Some(reference) = self.reference() {
            self.record(reference, None, false);
            return true;
        }
        self.offset = start;
        self.symbolic_reference()
    }

    fn symbolic_reference(&mut self) -> bool {
        if self.rest().starts_with('[') {
            let Some(table) = self.table else {
                return false;
            };
            return self
                .selector()
                .is_some_and(|selector| (self.resolve_name)(None, table, Some(selector)));
        }
        let Some(sheet) = self.qualifier() else {
            return false;
        };
        let name_start = self.offset;
        self.offset += self
            .rest()
            .char_indices()
            .take_while(|&(index, ch)| {
                if index == 0 {
                    name_start_char(ch)
                } else {
                    name_char(ch)
                }
            })
            .map(|(_, ch)| ch.len_utf8())
            .sum::<usize>();
        let name = &self.text[name_start..self.offset];
        if !valid_defined_name(name) {
            return false;
        }
        let selector = if self.rest().starts_with('[') {
            if sheet.is_some() {
                return false;
            }
            let Some(selector) = self.selector() else {
                return false;
            };
            Some(selector)
        } else {
            None
        };
        (self.resolve_name)(sheet.as_deref(), name, selector)
    }

    fn selector(&mut self) -> Option<Selector<'a>> {
        if !self.take(b'[') {
            return None;
        }
        let mut row = self.rest().starts_with('@');
        self.offset += usize::from(row);
        if self.rest().starts_with('[') {
            let mut first = self.bracketed_label(true)?;
            if first.starts_with('#') {
                if row || !table_item(first) || !self.take(b',') {
                    return None;
                }
                row = first.eq_ignore_ascii_case("#This Row");
                first = self.bracketed_label(true)?;
            }
            let selector = if self.take(b':') {
                let last = self.bracketed_label(true)?;
                if row {
                    Selector::RowColumns(first, last)
                } else {
                    Selector::Columns(first, last)
                }
            } else if row {
                Selector::RowColumn(first)
            } else {
                Selector::Column(first)
            };
            return self.take(b']').then_some(selector);
        }
        let label = self.bracketed_label(false)?;
        if label.starts_with('#') {
            (!row && table_item(label)).then_some(Selector::Item(label))
        } else if row {
            Some(Selector::RowColumn(label))
        } else {
            Some(Selector::Column(label))
        }
    }

    fn bracketed_label(&mut self, opening: bool) -> Option<&'a str> {
        if opening && !self.take(b'[') {
            return None;
        }
        let label = self.rest().split_once(']')?.0;
        if label.is_empty()
            || label.starts_with(' ')
            || label.ends_with(' ')
            || label
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '[' | '\'' | '@' | ':' | '\\'))
        {
            return None;
        }
        let start = self.offset;
        self.offset += label.len() + 1;
        Some(&self.text[start..self.offset - 1])
    }

    fn record(
        &mut self,
        reference: ParsedReference,
        last: Option<Range<usize>>,
        reads_reference_text: bool,
    ) {
        if let Some(references) = self.references.as_mut() {
            let end = last.as_ref().map_or(reference.address.end, |last| last.end);
            references.push(Reference {
                name: reference.name,
                whole: reference.start..end,
                first: reference.address,
                last,
                kind: reference.kind,
                reads_reference_text,
            });
        }
    }

    fn reference(&mut self) -> Option<ParsedReference> {
        self.typed_reference(ReferenceKind::Cells)
    }

    fn range_start(&mut self) -> Option<ParsedReference> {
        let offset = self.offset;
        if let Some(reference) = self.reference() {
            return Some(reference);
        }
        if self.references.is_some() {
            for kind in [ReferenceKind::Columns, ReferenceKind::Rows] {
                self.offset = offset;
                if let Some(reference) = self.typed_reference(kind) {
                    return Some(reference);
                }
            }
        }
        self.offset = offset;
        None
    }

    fn typed_reference(&mut self, kind: ReferenceKind) -> Option<ParsedReference> {
        self.peek();
        let start = self.offset;
        let name = self.qualifier()?;
        if self.rest().starts_with(' ') {
            return None;
        }
        let address = self.offset;
        let coordinate = self.coordinate(kind)?;
        if self.rest().chars().next().is_some_and(name_char) {
            return None;
        }
        Some(ParsedReference {
            name,
            start,
            address: address..self.offset,
            coordinate,
            kind,
        })
    }

    fn coordinate(&mut self, kind: ReferenceKind) -> Option<(usize, u32)> {
        if kind == ReferenceKind::Cells {
            return self.cell();
        }
        if self.rest().starts_with('$') {
            self.offset += 1;
        }
        if kind == ReferenceKind::Rows {
            let row = self.digits();
            let position = row.parse().ok()?;
            return (!row.starts_with('0') && (1..=1_048_576).contains(&position))
                .then_some((0, position));
        }
        let length = self
            .rest()
            .bytes()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        let end = self.offset + length;
        let column = column_number(&self.text[self.offset..end].to_ascii_uppercase())?;
        self.offset = end;
        Some((column, 0))
    }

    fn range_endpoint(&mut self, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let len = self
            .rest()
            .bytes()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        let name = self.rest()[..len].to_ascii_uppercase();
        if !matches!(name.as_str(), "INDEX" | "OFFSET" | "INDIRECT") {
            return false;
        }
        self.offset += len;
        self.take(b'(') && self.function(&name, depth)
    }

    fn qualifier(&mut self) -> Option<Option<String>> {
        let name = if self.rest().starts_with('\'') {
            let name = self.quoted_sheet()?;
            if !(self.sheet_exists)(&name) {
                return None;
            }
            Some(name)
        } else {
            let len = self
                .rest()
                .bytes()
                .take_while(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
                .count();
            if len == 0 || !self.rest()[len..].starts_with('!') {
                None
            } else {
                let name = &self.text[self.offset..self.offset + len];
                if name.len() > 31
                    || !name
                        .as_bytes()
                        .first()
                        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                    || !(self.sheet_exists)(name)
                {
                    return None;
                }
                self.offset += len + 1;
                Some(name.to_owned())
            }
        };
        Some(name)
    }

    fn quoted_sheet(&mut self) -> Option<String> {
        self.offset += 1;
        let mut name = String::new();
        let mut units = 0;
        while let Some(ch) = self.rest().chars().next() {
            self.offset += ch.len_utf8();
            if ch == '\'' && self.rest().starts_with('!') {
                self.offset += 1;
                return (!name.trim().is_empty()).then_some(name);
            }
            if ch == '\'' && self.rest().starts_with('\'') {
                self.offset += 1;
            } else if !ch.is_alphanumeric()
                && !matches!(ch, ' ' | '_' | '.' | '-' | '+' | '(' | ')')
            {
                return None;
            }
            units += ch.len_utf16();
            if units > 31 {
                return None;
            }
            name.push(ch);
        }
        None
    }

    fn number(&mut self) -> bool {
        let start = self.offset;
        self.digits();
        if self.rest().starts_with('.') {
            self.offset += 1;
            self.digits();
        }
        if self.rest().starts_with(['e', 'E']) {
            self.offset += 1;
            if self.rest().starts_with(['+', '-']) {
                self.offset += 1;
            }
            self.digits();
        }
        self.text[start..self.offset]
            .parse::<f64>()
            .is_ok_and(f64::is_finite)
    }

    fn cell(&mut self) -> Option<(usize, u32)> {
        self.peek();
        if self.rest().starts_with('$') {
            self.offset += 1;
        }
        let start = self.offset;
        self.offset += self
            .rest()
            .bytes()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        let column = column_number(&self.text[start..self.offset].to_ascii_uppercase())?;
        if self.rest().starts_with('$') {
            self.offset += 1;
        }
        let row = self.digits();
        let row_number = row.parse().ok()?;
        (!row.starts_with('0') && (1..=1_048_576).contains(&row_number))
            .then_some((column, row_number))
    }

    fn function(&mut self, name: &str, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        if name == "INDIRECT" {
            return self.indirect(depth);
        }
        if self.references.is_some() && matches!(name, "ROW" | "COLUMN") && self.take(b')') {
            return true;
        }
        let bounds = match name {
            "SUM" | "AVERAGE" | "MIN" | "MAX" | "COUNT" | "COUNTA" | "PRODUCT" | "MEDIAN" => 1..=64,
            "ABS" | "INT" | "SQRT" => 1..=1,
            "ROUND" | "ROUNDUP" | "ROUNDDOWN" | "MOD" => 2..=2,
            "OFFSET" if self.references.is_some() => 3..=5,
            "INDEX" | "MATCH" if self.references.is_some() => 2..=3,
            "ROW" | "ROWS" | "COLUMN" | "COLUMNS" if self.references.is_some() => 1..=1,
            _ => return false,
        };
        for argument in 1..=*bounds.end() {
            let ranges = match name {
                "INDEX" | "OFFSET" => argument == 1,
                "MATCH" => argument == 2,
                "ROW" | "ROWS" | "COLUMN" | "COLUMNS" => true,
                _ => *bounds.end() > 2,
            };
            let omitted = self.peek() == Some(b',')
                && matches!((name, argument), ("INDEX", 2) | ("OFFSET", 4));
            if !omitted && !self.expression(depth, ranges) {
                return false;
            }
            if self.take(b')') {
                return bounds.contains(&argument);
            }
            if !self.take(b',') {
                return false;
            }
        }
        false
    }

    fn indirect(&mut self, depth: usize) -> bool {
        if self.peek() != Some(b'"') && self.references.is_some() {
            let Some(precedent) = self.reference() else {
                return false;
            };
            if self.indirect_a1() != Some(true) || !self.take(b')') {
                return false;
            }
            self.record(precedent, None, true);
            return true;
        }
        let Some(mut target) = self.quoted_text() else {
            return false;
        };
        let mut numeric_suffix = false;
        while self.take(b'&') {
            if self.peek() == Some(b'"') {
                let Some(next) = self.quoted_text() else {
                    return false;
                };
                target.push_str(&next);
            } else {
                let start = self.offset;
                let digits = self.digits();
                if !digits.is_empty() {
                    if digits.len() > 15 || (digits.starts_with('0') && digits.len() > 1) {
                        return false;
                    }
                    target.push_str(digits);
                } else if self.references.is_some() {
                    let letters = self
                        .rest()
                        .bytes()
                        .take_while(u8::is_ascii_alphabetic)
                        .count();
                    let function = self.text[start..start + letters].to_ascii_uppercase();
                    if !matches!(function.as_str(), "ROW" | "ROWS" | "COLUMN" | "COLUMNS") {
                        return false;
                    }
                    self.offset += letters;
                    if !self.take(b'(') || !self.function(&function, depth + 1) {
                        return false;
                    }
                    // This numeric expression can append digits only, so it
                    // cannot redirect the reference to a sheet or defined name.
                    target.push('1');
                    numeric_suffix = true;
                    break;
                } else {
                    return false;
                }
            }
            if target.len() > MAX_INDIRECT_TEXT {
                return false;
            }
        }
        let Some(a1) = self.indirect_a1() else {
            return false;
        };
        if !self.take(b')')
            || target.is_empty()
            || target.len() > MAX_INDIRECT_TEXT
            || target.trim() != target
        {
            return false;
        }
        // INDIRECT text stays unchanged when rows or columns move. Validate
        // its target without adding its coordinates to the rebase spans.
        let mut reference = Parser {
            text: &target,
            offset: 0,
            sheet_exists: &self.sheet_exists,
            resolve_name: &mut self.resolve_name,
            references: Some(Vec::new()),
            table: self.table,
        };
        if a1 {
            if let Some(first) = reference.range_start() {
                if reference.offset == target.len() && first.kind == ReferenceKind::Cells {
                    // A row prefix would concatenate two numbers and could
                    // produce an out-of-grid identifier resolving as a name.
                    return !numeric_suffix
                        || target[first.address.start..target.len() - 1]
                            .bytes()
                            .all(|byte| byte.is_ascii_alphabetic() || byte == b'$');
                }
                if !numeric_suffix && reference.take(b':') {
                    return reference.coordinate(first.kind).is_some_and(|last| {
                        reference.offset == target.len()
                            && (first.kind != ReferenceKind::Cells
                                || valid_range(first.coordinate, last))
                    });
                }
            }
        } else if !numeric_suffix
            && reference.qualifier().is_some()
            && r1c1_reference(reference.rest())
        {
            return true;
        }
        if numeric_suffix {
            return false;
        }
        reference.offset = 0;
        reference.symbolic_reference() && reference.offset == target.len()
    }

    fn indirect_a1(&mut self) -> Option<bool> {
        if !self.take(b',') {
            return Some(true);
        }
        self.peek();
        let length = self
            .rest()
            .bytes()
            .take_while(u8::is_ascii_alphanumeric)
            .count();
        let a1 = match self.rest()[..length].to_ascii_uppercase().as_str() {
            "TRUE" | "1" => true,
            "FALSE" | "0" => false,
            _ => return None,
        };
        self.offset += length;
        Some(a1)
    }

    fn quoted_text(&mut self) -> Option<String> {
        if !self.take(b'"') {
            return None;
        }
        let mut text = String::new();
        loop {
            let end = self.rest().find('"')?;
            if text.len() + end > MAX_INDIRECT_TEXT {
                return None;
            }
            text.push_str(&self.rest()[..end]);
            self.offset += end + 1;
            if !self.rest().starts_with('"') {
                return Some(text);
            }
            text.push('"');
            self.offset += 1;
        }
    }
}

fn r1c1_coordinate(input: &str) -> Option<ReferenceKind> {
    let input = input.to_ascii_uppercase();
    let axis = |input: &str, limit: i32| {
        if let Some(relative) = input.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            relative
                .strip_prefix('-')
                .unwrap_or(relative)
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                && relative
                    .parse::<i32>()
                    .is_ok_and(|value| (-limit + 1..limit).contains(&value))
        } else {
            input.is_empty()
                || (!input.starts_with('0')
                    && input.bytes().all(|byte| byte.is_ascii_digit())
                    && input
                        .parse::<i32>()
                        .is_ok_and(|value| (1..=limit).contains(&value)))
        }
    };
    if let Some(row) = input.strip_prefix('R') {
        if let Some((row, column)) = row.split_once('C') {
            (axis(row, 1_048_576) && axis(column, 16_384)).then_some(ReferenceKind::Cells)
        } else {
            (!row.is_empty() && axis(row, 1_048_576)).then_some(ReferenceKind::Rows)
        }
    } else {
        input
            .strip_prefix('C')
            .filter(|column| !column.is_empty() && axis(column, 16_384))?;
        Some(ReferenceKind::Columns)
    }
}

fn r1c1_reference(input: &str) -> bool {
    let (first, last) = input
        .split_once(':')
        .map_or((input, None), |(first, last)| (first, Some(last)));
    r1c1_coordinate(first)
        .is_some_and(|kind| last.is_none_or(|last| r1c1_coordinate(last) == Some(kind)))
}

fn name_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '.')
}

fn table_item(name: &str) -> bool {
    ["#All", "#Data", "#Headers", "#This Row"]
        .iter()
        .any(|item| name.eq_ignore_ascii_case(item))
}

fn name_start_char(ch: char) -> bool {
    ch.is_alphabetic() || matches!(ch, '_' | '\\')
}

pub(super) fn valid_defined_name(name: &str) -> bool {
    let mut chars = name.chars();
    if name.encode_utf16().count() > 255
        || !chars.next().is_some_and(name_start_char)
        || !chars.all(name_char)
    {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    !matches!(upper.as_str(), "R" | "C" | "TRUE" | "FALSE")
        && super::address_parts(&upper).is_none()
        && !upper
            .strip_prefix('R')
            .and_then(|rest| rest.split_once('C'))
            .is_some_and(|(row, col)| {
                row.bytes().all(|byte| byte.is_ascii_digit())
                    && col.bytes().all(|byte| byte.is_ascii_digit())
            })
}

fn valid_range(first: (usize, u32), last: (usize, u32)) -> bool {
    let columns = first.0.abs_diff(last.0) as u64 + 1;
    let rows = u64::from(first.1.abs_diff(last.1)) + 1;
    columns * rows <= MAX_RANGE_CELLS
}
