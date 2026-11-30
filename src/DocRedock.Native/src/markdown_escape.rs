use core::mem::{size_of, MaybeUninit};

const LITERAL: u32 = 0;
const REVERSIBLE: u32 = 1;
const HTML: u32 = 2;

struct Output<'a> {
    buffer: &'a mut [MaybeUninit<u16>],
    written: usize,
    changed: bool,
}

impl Output<'_> {
    fn unit(&mut self, value: u16) {
        if let Some(slot) = self.buffer.get_mut(self.written) {
            slot.write(value);
        }
        self.written += 1;
    }

    fn escape(&mut self, text: &[u8]) {
        self.changed = true;
        for &byte in text {
            self.unit(u16::from(byte));
        }
    }

    fn numeric_entity(&mut self, mut value: u32) {
        let mut digits = [0; 7];
        let mut first = digits.len();
        loop {
            first -= 1;
            digits[first] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.escape(b"&#");
        self.escape(&digits[first..]);
        self.unit(b';' as u16);
    }
}

fn ascii_letter(value: u16) -> bool {
    matches!(value, 0x41..=0x5a | 0x61..=0x7a)
}

fn ascii_digit(value: u16) -> bool {
    matches!(value, 0x30..=0x39)
}

fn looks_like_entity(value: &[u16]) -> bool {
    let (body, matches): (&[u16], fn(u16) -> bool) = match value {
        [0x23, 0x78 | 0x58, rest @ ..] => (rest, |unit| {
            ascii_digit(unit) || matches!(unit, 0x41..=0x46 | 0x61..=0x66)
        }),
        [0x23, rest @ ..] => (rest, ascii_digit),
        [letter, ..] if ascii_letter(*letter) => {
            (value, |unit| ascii_digit(unit) || ascii_letter(unit))
        }
        _ => return false,
    };
    let count = body.iter().take_while(|&&unit| matches(unit)).count();
    count != 0 && body.get(count) == Some(&0x3b)
}

fn markdown(input: &[u16], profile: u32, output: &mut Output<'_>) {
    let mut pending_close = false;
    for (index, &unit) in input.iter().enumerate() {
        let tail = &input[index + 1..];
        match unit {
            0x5c | 0x2a | 0x5f | 0x7e | 0x60 | 0x5b | 0x5d => {
                output.escape(b"\\");
                output.unit(unit);
            }
            0x3c if profile == REVERSIBLE
                || tail.first().is_some_and(|&next| {
                    matches!(next, 0x2f | 0x21 | 0x3f) || ascii_letter(next)
                }) =>
            {
                output.escape(b"&lt;");
                pending_close = true;
            }
            0x3e if profile == REVERSIBLE || pending_close => {
                output.escape(b"&gt;");
                pending_close = false;
            }
            0x26 if profile == REVERSIBLE || looks_like_entity(tail) => output.escape(b"&amp;"),
            0x0a => {
                pending_close = false;
                output.unit(unit);
            }
            0xfdd0 | 0xfdd1 if profile == LITERAL => output.escape(b"~~"),
            0xfdd2 if profile == LITERAL => output.escape(b"<u>"),
            0xfdd3 if profile == LITERAL => output.escape(b"</u>"),
            0xfdd4 if profile == LITERAL => output.escape(b"<ins>"),
            0xfdd5 if profile == LITERAL => output.escape(b"</ins>"),
            0xfdd6 if profile == LITERAL => output.escape(b"<del>"),
            0xfdd7 if profile == LITERAL => output.escape(b"</del>"),
            _ => output.unit(unit),
        }
    }
}

fn html(input: &[u16], output: &mut Output<'_>) {
    // Preserve the renderer's wire format: decimal entities for Latin-1
    // 160..255 and supplementary characters, with BMP Unicode kept verbatim.
    let mut remaining = input.iter().copied().peekable();
    while let Some(unit) = remaining.next() {
        match unit {
            0x26 => output.escape(b"&amp;"),
            0x27 => output.escape(b"&#39;"),
            0x22 => output.escape(b"&quot;"),
            0x3c => output.escape(b"&lt;"),
            0x3e => output.escape(b"&gt;"),
            0xa0..=0xff => output.numeric_entity(u32::from(unit)),
            0xd800..=0xdbff if matches!(remaining.peek(), Some(0xdc00..=0xdfff)) => {
                let low = remaining.next().expect("peeked low surrogate");
                let scalar = 0x10000 + ((u32::from(unit) - 0xd800) << 10) + u32::from(low) - 0xdc00;
                output.numeric_entity(scalar);
            }
            0xd800..=0xdfff => {
                output.changed = true;
                output.unit(0xfffd);
            }
            _ => output.unit(unit),
        }
    }
}

/// Returns zero for unchanged text, the required expanded length otherwise, or
/// -1 for invalid arguments. A short output receives only the fitting prefix;
/// callers can use the returned length to allocate another buffer and retry.
///
/// # Safety
///
/// Nonempty input must be initialized, and both buffers must be valid for
/// their given UTF-16 lengths, aligned and disjoint. A zero-length buffer may
/// have a null pointer. Output units need no initial value.
#[no_mangle]
pub unsafe extern "C" fn dr_markdown_escape(
    profile: u32,
    input: *const u16,
    input_len: usize,
    output: *mut u16,
    output_len: usize,
) -> isize {
    // The longest expansion is ten UTF-16 units including its delimiters.
    if profile > HTML
        || input_len > isize::MAX as usize / 10
        || output_len > isize::MAX as usize / size_of::<u16>()
        || (input_len != 0 && input.is_null())
        || (output_len != 0 && output.is_null())
    {
        return -1;
    }
    // SAFETY: nonempty buffer lengths have been checked and the caller
    // provides aligned and disjoint allocations for them.
    let (input, output) = unsafe {
        (
            if input_len == 0 {
                &[]
            } else {
                core::slice::from_raw_parts(input, input_len)
            },
            if output_len == 0 {
                &mut []
            } else {
                core::slice::from_raw_parts_mut(output.cast::<MaybeUninit<u16>>(), output_len)
            },
        )
    };
    let mut result = Output {
        buffer: output,
        written: 0,
        changed: false,
    };
    if profile == HTML {
        html(input, &mut result);
    } else {
        markdown(input, profile, &mut result);
    }
    if result.changed {
        result.written as isize
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn escaped(profile: u32, input: &[u16]) -> Vec<u16> {
        let mut output = vec![0; input.len() * 10];
        let count = unsafe {
            dr_markdown_escape(
                profile,
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        if count == 0 {
            input.to_vec()
        } else {
            output.truncate(count as usize);
            output
        }
    }

    fn text(profile: u32, input: &str) -> String {
        String::from_utf16(&escaped(profile, &input.encode_utf16().collect::<Vec<_>>())).unwrap()
    }

    #[test]
    fn readable_policy_preserves_comparisons_and_escape_context() {
        assert_eq!(
            text(LITERAL, "<tag>\n>a < b &amp; &#X413; &mail-letter; &B9;"),
            "&lt;tag&gt;\n>a < b &amp;amp; &amp;#X413; &mail-letter; &amp;B9;"
        );
        assert_eq!(
            text(LITERAL, "<tag\n> abc [x]*"),
            "&lt;tag\n> abc \\[x\\]\\*"
        );
    }

    #[test]
    fn formatting_markers_are_rendered_only_by_the_readable_policy() {
        let raw = "\u{fdd0}A\u{fdd1} \u{fdd2}B\u{fdd3} \u{fdd4}C\u{fdd5} \u{fdd6}D\u{fdd7}";
        assert_eq!(
            text(LITERAL, raw),
            "~~A~~ <u>B</u> <ins>C</ins> <del>D</del>"
        );
        assert_eq!(text(REVERSIBLE, raw), raw);
        assert_eq!(text(REVERSIBLE, "< > & [x]*"), "&lt; &gt; &amp; \\[x\\]\\*");
    }

    #[test]
    fn html_has_stable_entities_and_surrogate_handling() {
        assert_eq!(
            text(HTML, "a<&>\"' © Français 日💡"),
            "a&lt;&amp;&gt;&quot;&#39; &#169; Fran&#231;ais 日&#128161;"
        );
        assert_eq!(
            escaped(HTML, &[0xd800, b'x' as u16, 0xdc00]),
            [0xfffd, b'x' as u16, 0xfffd]
        );
        assert_eq!(
            escaped(REVERSIBLE, &[0xd800, 0xdc00, 0xd800]),
            [0xd800, 0xdc00, 0xd800]
        );
    }

    #[test]
    fn short_buffer_receives_prefix_but_reports_full_length() {
        let input = [b'&' as u16; 2];
        let mut output = [0u16; 3];
        let count = unsafe {
            dr_markdown_escape(
                HTML,
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        assert_eq!(count, 10);
        assert_eq!(output, [b'&' as u16, b'a' as u16, b'm' as u16]);
    }
}
