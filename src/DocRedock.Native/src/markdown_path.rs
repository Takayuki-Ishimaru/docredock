use std::slice;

const SAFE_PUNCTUATION: &[u8] = b"/-._~!$&'*+,;=:@";
const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn escape(code_unit: u16) -> bool {
    code_unit <= 0x7f
        && !(code_unit as u8).is_ascii_alphanumeric()
        && !SAFE_PUNCTUATION.contains(&(code_unit as u8))
}

/// Returns the encoded UTF-16 length. A null output with zero capacity only
/// measures the result. Negative return values indicate invalid arguments.
///
/// # Safety
/// Nonempty buffers must point to the supplied number of aligned UTF-16 code
/// units. The input and output must not overlap.
#[no_mangle]
pub unsafe extern "C" fn dr_markdown_path(
    input: *const u16,
    len: i32,
    output: *mut u16,
    capacity: i32,
) -> i32 {
    if len < 0 || capacity < 0 || (len > 0 && input.is_null()) {
        return -1;
    }
    let limit = isize::MAX as usize / size_of::<u16>();
    if len as usize > limit || capacity as usize > limit {
        return -1;
    }
    let input = if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(input, len as usize) }
    };
    if output.is_null() {
        if capacity != 0 {
            return -1;
        }
        let escapes = input.iter().filter(|&&unit| escape(unit)).count();
        return i32::try_from(input.len() + 2 * escapes).unwrap_or(-1);
    }
    let output = unsafe { slice::from_raw_parts_mut(output, capacity as usize) };
    let mut written = 0;
    for &unit in input {
        if escape(unit) {
            let Some(chunk) = output.get_mut(written..written + 3) else {
                return -1;
            };
            chunk.copy_from_slice(&[
                u16::from(b'%'),
                u16::from(HEX[usize::from(unit >> 4)]),
                u16::from(HEX[usize::from(unit & 15)]),
            ]);
            written += 3;
        } else {
            let Some(slot) = output.get_mut(written) else {
                return -1;
            };
            *slot = unit;
            written += 1;
        }
    }
    written as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn preserves_slashes_and_utf16_code_units_and_uppercases_escapes() {
        let input = [b'/' as u16, b' ' as u16, b'%' as u16, 0x65e5, 0xd800, 0x7f];
        let expected = [
            b'/' as u16,
            37,
            50,
            48,
            37,
            50,
            53,
            0x65e5,
            0xd800,
            37,
            55,
            70,
        ];
        assert_eq!(
            unsafe { dr_markdown_path(input.as_ptr(), 6, ptr::null_mut(), 0) },
            12
        );
        let mut output = [0; 12];
        assert_eq!(
            unsafe { dr_markdown_path(input.as_ptr(), 6, output.as_mut_ptr(), 12) },
            12
        );
        assert_eq!(output, expected);
        assert_eq!(
            unsafe { dr_markdown_path(input.as_ptr(), 6, output.as_mut_ptr(), 11) },
            -1
        );
    }
}
