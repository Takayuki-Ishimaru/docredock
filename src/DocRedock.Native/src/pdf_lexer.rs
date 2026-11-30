//! Token boundaries for PDF dictionaries and content operands.

use std::slice;

const LITERAL_OPEN: u16 = b'(' as u16;
const LITERAL_CLOSE: u16 = b')' as u16;
const ANGLE_OPEN: u16 = b'<' as u16;
const ANGLE_CLOSE: u16 = b'>' as u16;
const ARRAY_OPEN: u16 = b'[' as u16;
const ARRAY_CLOSE: u16 = b']' as u16;
const ESCAPE: u16 = b'\\' as u16;
const COMMENT: u16 = b'%' as u16;
const NAME: u16 = b'/' as u16;
const REFERENCE: u16 = b'R' as u16;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DictionaryRange {
    key_start: i32,
    key_end: i32,
    value_start: i32,
    value_end: i32,
}

/// Lists entry ranges in the first dictionary. The return value is the full
/// count, even when only the prefix fits in the caller's buffer.
///
/// # Safety
/// The nonempty input and output must be separate, aligned, and valid for
/// `len` readable UTF-16 units and `capacity` writable records respectively.
#[no_mangle]
pub unsafe extern "C" fn dr_pdf_dictionary_ranges(
    input: *const u16,
    len: i32,
    output: *mut DictionaryRange,
    capacity: i32,
) -> i32 {
    if !valid_region(input, len) || !valid_region(output, capacity) {
        return -1;
    }
    let text = if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(input, len as usize) }
    };
    let Some(open) = text
        .windows(2)
        .position(|pair| pair == [ANGLE_OPEN, ANGLE_OPEN])
    else {
        return 0;
    };
    let mut index = open + 2;
    let mut count = 0;
    loop {
        index = skip_space(text, index);
        match text.get(index) {
            None | Some(&ANGLE_CLOSE) => break,
            Some(&NAME) => {}
            _ => {
                index = skip_value(text, index);
                continue;
            }
        }
        let key_start = index + 1;
        let key_end = name_end(text, key_start);
        let value_start = skip_space(text, key_end);
        let value_end = skip_value(text, value_start);
        if count < capacity as usize {
            unsafe {
                output.add(count).write(DictionaryRange {
                    key_start: key_start as i32,
                    key_end: key_end as i32,
                    value_start: value_start as i32,
                    value_end: value_end as i32,
                });
            }
        }
        count += 1;
        index = value_end;
    }
    count as i32
}

/// Returns the selected token boundary in UTF-16 units, or -1 for an unfinished
/// literal or hexadecimal token. -2 indicates an invalid ABI argument.
///
/// # Safety
/// A nonempty input must address `len` readable, aligned UTF-16 units.
#[no_mangle]
pub unsafe extern "C" fn dr_pdf_lex_boundary(
    input: *const u16,
    len: i32,
    start: i32,
    operation: i32,
) -> i32 {
    if start < 0 || !valid_region(input, len) {
        return -2;
    }
    let text = if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(input, len as usize) }
    };
    let index = start as usize;
    match operation {
        0 => name_end(text, index) as i32,
        1 => skip_space(text, index) as i32,
        2 => skip_value(text, index) as i32,
        3 => literal_end(text, index).map_or(-1, |end| end as i32),
        4 => hex_end(text, index).map_or(-1, |end| end as i32),
        _ => -2,
    }
}

pub(super) fn valid_region<T>(pointer: *const T, length: i32) -> bool {
    length == 0
        || (length > 0
            && !pointer.is_null()
            && pointer.is_aligned()
            && length as usize <= isize::MAX as usize / size_of::<T>())
}

pub(super) fn is_space(unit: u16) -> bool {
    matches!(unit, 0x0009..=0x000d | 0x0020 | 0x0085 | 0x00a0 | 0x1680 |
        0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000)
}

fn is_delimiter(unit: u16) -> bool {
    matches!(
        unit,
        COMMENT
            | LITERAL_OPEN
            | LITERAL_CLOSE
            | NAME
            | ANGLE_OPEN
            | ANGLE_CLOSE
            | ARRAY_OPEN
            | ARRAY_CLOSE
    ) || unit == u16::from(b'{')
        || unit == u16::from(b'}')
}

fn is_digit(unit: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&unit)
}

fn name_end(text: &[u16], mut index: usize) -> usize {
    while text
        .get(index)
        .is_some_and(|&unit| !is_space(unit) && !is_delimiter(unit))
    {
        index += 1;
    }
    index
}

fn skip_space(text: &[u16], mut index: usize) -> usize {
    while let Some(&unit) = text.get(index) {
        if unit == 0 || is_space(unit) {
            index += 1;
        } else if unit == COMMENT {
            while text
                .get(index)
                .is_some_and(|&c| c != u16::from(b'\r') && c != u16::from(b'\n'))
            {
                index += 1;
            }
        } else {
            break;
        }
    }
    index
}

fn skip_value(text: &[u16], index: usize) -> usize {
    let Some(&unit) = text.get(index) else {
        return text.len();
    };
    match unit {
        ANGLE_OPEN if text.get(index + 1) == Some(&ANGLE_OPEN) => {
            return skip_bracketed(text, index)
        }
        ANGLE_OPEN => return skip_hex(text, index),
        ARRAY_OPEN => return skip_bracketed(text, index),
        LITERAL_OPEN => return literal_end(text, index).unwrap_or(text.len()),
        NAME => return name_end(text, index + 1),
        _ => {}
    }
    let end = name_end(text, index);
    if end == index {
        return index + 1;
    }
    if is_digit(unit) {
        let generation = skip_space(text, end);
        let mut generation_end = generation;
        while text.get(generation_end).is_some_and(|&c| is_digit(c)) {
            generation_end += 1;
        }
        if generation_end > generation && text.get(generation_end).is_some_and(|&c| is_space(c)) {
            let keyword = skip_space(text, generation_end);
            if text.get(keyword) == Some(&REFERENCE)
                && text
                    .get(keyword + 1)
                    .is_none_or(|&c| is_space(c) || is_delimiter(c))
            {
                return keyword + 1;
            }
        }
    }
    end
}

fn skip_bracketed(text: &[u16], mut index: usize) -> usize {
    // The dictionary and array delimiters share a depth counter, as in the
    // extractor's recovery rules for mixed or incomplete PDF values.
    let mut depth = 0;
    while let Some(&unit) = text.get(index) {
        match unit {
            LITERAL_OPEN => index = literal_end(text, index).unwrap_or(text.len()),
            COMMENT => index = skip_space(text, index),
            ANGLE_OPEN if text.get(index + 1) == Some(&ANGLE_OPEN) => {
                depth += 1;
                index += 2;
            }
            ANGLE_OPEN => index = skip_hex(text, index),
            ARRAY_OPEN => {
                depth += 1;
                index += 1;
            }
            ANGLE_CLOSE if text.get(index + 1) == Some(&ANGLE_CLOSE) => {
                depth -= 1;
                index += 2;
                if depth <= 0 {
                    return index;
                }
            }
            ARRAY_CLOSE => {
                depth -= 1;
                index += 1;
                if depth <= 0 {
                    return index;
                }
            }
            _ => index += 1,
        }
    }
    text.len()
}

fn skip_hex(text: &[u16], index: usize) -> usize {
    text[index + 1..]
        .iter()
        .position(|&c| c == ANGLE_CLOSE)
        .map_or(text.len(), |offset| index + 2 + offset)
}

fn literal_end(text: &[u16], mut index: usize) -> Option<usize> {
    let mut depth = 0;
    while let Some(&unit) = text.get(index) {
        index += 1;
        match unit {
            ESCAPE => index += 1,
            LITERAL_OPEN => depth += 1,
            LITERAL_CLOSE => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn hex_end(text: &[u16], index: usize) -> Option<usize> {
    for (offset, &unit) in text.get(index + 1..)?.iter().enumerate() {
        if unit == ANGLE_CLOSE {
            return Some(index + offset + 2);
        }
        if !is_space(unit) && !u8::try_from(unit).is_ok_and(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn entries(text: &str) -> Vec<(String, String)> {
        let text: Vec<u16> = text.encode_utf16().collect();
        let count = unsafe {
            dr_pdf_dictionary_ranges(text.as_ptr(), text.len() as i32, ptr::null_mut(), 0)
        };
        let mut out = vec![
            DictionaryRange {
                key_start: 0,
                key_end: 0,
                value_start: 0,
                value_end: 0
            };
            count as usize
        ];
        assert_eq!(
            unsafe {
                dr_pdf_dictionary_ranges(text.as_ptr(), text.len() as i32, out.as_mut_ptr(), count)
            },
            count
        );
        out.into_iter()
            .map(|entry| {
                (
                    String::from_utf16(&text[entry.key_start as usize..entry.key_end as usize])
                        .unwrap(),
                    String::from_utf16(&text[entry.value_start as usize..entry.value_end as usize])
                        .unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn dictionary_keeps_order_duplicates_and_only_direct_children() {
        let text = "prefix << [malformed] /F#31 << /Ignored (a\\)b) /A [<de> (x(y)z)] >> /Ref\u{a0}12 % note\r\n 0\tR /Ref /Last >>";
        assert_eq!(
            entries(text),
            vec![
                (
                    "F#31".into(),
                    "<< /Ignored (a\\)b) /A [<de> (x(y)z)] >>".into()
                ),
                ("Ref".into(), "12 % note\r\n 0\tR".into()),
                ("Ref".into(), "/Last".into()),
            ]
        );
    }

    #[test]
    fn tolerates_recovery_boundaries() {
        assert_eq!(entries("no dictionary"), []);
        assert_eq!(entries("<< /End "), [("End".into(), String::new())]);
        assert_eq!(
            entries("<< /Unclosed (abc"),
            [("Unclosed".into(), "(abc".into())]
        );
        assert_eq!(
            entries("<< /N 3 0 RTHIS /X <bad> >>"),
            [("N".into(), "3".into()), ("X".into(), "<bad>".into()),]
        );
    }

    #[test]
    fn token_offsets_preserve_dotnet_whitespace_and_utf16_units() {
        let text: Vec<u16> = " \0%comment\r\n\u{2007}(a😀(b)\\)c)<a \u{a0}3><oops>"
            .encode_utf16()
            .collect();
        let first = skip_space(&text, 0);
        assert_eq!(text[first], 40);
        let end = literal_end(&text, first).unwrap();
        assert_eq!(
            String::from_utf16(&text[first..end]).unwrap(),
            "(a😀(b)\\)c)"
        );
        let hex = hex_end(&text, end).unwrap();
        assert_eq!(hex_end(&text, hex), None);
        assert_eq!(name_end(&[b'a' as u16, 0, b'b' as u16], 0), 3);
        assert_eq!(unsafe { dr_pdf_lex_boundary(ptr::null(), 0, 0, 3) }, -1);
        assert_eq!(unsafe { dr_pdf_lex_boundary(ptr::null(), 1, 0, 3) }, -2);
    }

    #[test]
    fn short_output_writes_only_the_available_prefix() {
        let text: Vec<u16> = "<< /First 1 /Second 2 >>".encode_utf16().collect();
        let empty = DictionaryRange {
            key_start: 0,
            key_end: 0,
            value_start: 0,
            value_end: 0,
        };
        let mut out = [empty; 2];
        assert_eq!(
            unsafe {
                dr_pdf_dictionary_ranges(text.as_ptr(), text.len() as i32, out.as_mut_ptr(), 1)
            },
            2
        );
        assert_eq!(out[1], empty);
        assert_eq!(
            String::from_utf16(&text[out[0].key_start as usize..out[0].key_end as usize]).unwrap(),
            "First"
        );
    }
}
