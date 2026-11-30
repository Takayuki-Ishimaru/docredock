//! PDF ASCIIHex and ASCII85 stream decoders exposed through a small C ABI.

const ARGUMENT_ERROR: i32 = -1;
const INVALID_ASCII85: i32 = -2;
const ASCII85_LIMIT: i32 = -3;
const ASCII85_ZERO_IN_TUPLE: i32 = -4;
const ASCII85_TUPLE_OVERFLOW: i32 = -5;

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0)
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn emit(
    byte: u8,
    output: &mut Option<&mut [u8]>,
    count: &mut usize,
    max_decoded_bytes: Option<i64>,
) -> Result<(), i32> {
    if max_decoded_bytes.is_some_and(|limit| *count as i64 >= limit) {
        return Err(ASCII85_LIMIT);
    }
    if *count == i32::MAX as usize {
        return Err(ARGUMENT_ERROR);
    }
    if let Some(out) = output.as_deref_mut() {
        if *count >= out.len() {
            return Err(ARGUMENT_ERROR);
        }
        out[*count] = byte;
    }
    *count += 1;
    Ok(())
}

fn decode_hex(input: &[u8], output: Option<&mut [u8]>) -> Result<usize, i32> {
    let mut output = output;
    let mut count = 0usize;
    let mut high = None;
    for &b in input {
        if b == b'>' {
            break;
        }
        if let Some(d) = hex_digit(b) {
            if let Some(h) = high.take() {
                emit((h << 4) | d, &mut output, &mut count, None)?;
            } else {
                high = Some(d);
            }
        }
    }
    if let Some(h) = high {
        emit(h << 4, &mut output, &mut count, None)?;
    }
    Ok(count)
}

fn decode_85(
    input: &[u8],
    max_decoded_bytes: i64,
    output: Option<&mut [u8]>,
) -> Result<usize, i32> {
    let mut output = output;
    let mut count = 0usize;
    let (mut tuple, mut digits) = (0u64, 0usize);
    for &b in input {
        if is_space(b) {
            continue;
        }
        if b == b'~' {
            break;
        }
        if b == b'z' {
            if digits != 0 {
                return Err(ASCII85_ZERO_IN_TUPLE);
            }
            for _ in 0..4 {
                emit(0, &mut output, &mut count, Some(max_decoded_bytes))?;
            }
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return Err(INVALID_ASCII85);
        }
        tuple = tuple
            .checked_mul(85)
            .and_then(|n| n.checked_add((b - b'!') as u64))
            .ok_or(INVALID_ASCII85)?;
        digits += 1;
        if digits == 5 {
            if tuple > u32::MAX as u64 {
                return Err(ASCII85_TUPLE_OVERFLOW);
            }
            for byte in (tuple as u32).to_be_bytes() {
                emit(byte, &mut output, &mut count, Some(max_decoded_bytes))?;
            }
            tuple = 0;
            digits = 0;
        }
    }
    if digits > 0 {
        let emit_count = digits - 1;
        for _ in digits..5 {
            tuple = tuple
                .checked_mul(85)
                .and_then(|n| n.checked_add(84))
                .ok_or(INVALID_ASCII85)?;
        }
        let bytes = (tuple as u32).to_be_bytes();
        for &byte in &bytes[..emit_count] {
            emit(byte, &mut output, &mut count, Some(max_decoded_bytes))?;
        }
    }
    Ok(count)
}

fn valid_input(ptr: *const u8, len: i32) -> bool {
    len >= 0 && (len == 0 || !ptr.is_null()) && (len as usize) <= isize::MAX as usize
}

fn valid_output(ptr: *mut u8, capacity: i32) -> bool {
    capacity >= 0 && (capacity == 0 || !ptr.is_null()) && (capacity as usize) <= isize::MAX as usize
}

/// Decode an ASCII85 buffer. `output == null && capacity == 0` is a sizing call.
///
/// # Safety
/// For nonempty input, `input` must point to `len` readable bytes. For a normal
/// call with nonzero capacity, `output` must point to `capacity` writable bytes.
/// The ranges must be disjoint. Null pointers are accepted for empty input and
/// for the sizing call. The caller must uphold these conditions for the duration
/// of this call. `max_decoded_bytes` must be nonnegative.
#[no_mangle]
pub unsafe extern "C" fn dr_pdf_decode_ascii85(
    input: *const u8,
    len: i32,
    output: *mut u8,
    capacity: i32,
    max_decoded_bytes: i64,
) -> i32 {
    if !valid_input(input, len)
        || capacity < 0
        || max_decoded_bytes < 0
        || (output.is_null() && capacity != 0)
        || (!output.is_null() && capacity == 0)
        || (capacity as usize) > isize::MAX as usize
    {
        return ARGUMENT_ERROR;
    }
    let source = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(input, len as usize) }
    };
    let target = if output.is_null() {
        None
    } else {
        Some(unsafe { std::slice::from_raw_parts_mut(output, capacity as usize) })
    };
    match decode_85(source, max_decoded_bytes, target) {
        Ok(count) if count <= i32::MAX as usize => count as i32,
        Ok(_) => ARGUMENT_ERROR,
        Err(error) => error,
    }
}

/// Decode an ASCIIHex buffer. `output == null && capacity == 0` is a sizing call.
///
/// # Safety
/// For nonempty input, `input` must point to `len` readable bytes. For a normal
/// call with nonzero capacity, `output` must point to `capacity` writable bytes.
/// The ranges must be disjoint. Null pointers are accepted for empty input and
/// for the sizing call. The caller must uphold these conditions for the duration
/// of this call.
#[no_mangle]
pub unsafe extern "C" fn dr_pdf_decode_asciihex(
    input: *const u8,
    len: i32,
    output: *mut u8,
    capacity: i32,
) -> i32 {
    if !valid_input(input, len)
        || !valid_output(output, capacity)
        || (output.is_null() != (capacity == 0))
    {
        return ARGUMENT_ERROR;
    }
    let source = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(input, len as usize) }
    };
    let target = if output.is_null() {
        None
    } else {
        Some(unsafe { std::slice::from_raw_parts_mut(output, capacity as usize) })
    };
    match decode_hex(source, target) {
        Ok(count) if count <= i32::MAX as usize => count as i32,
        Ok(_) => ARGUMENT_ERROR,
        Err(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn call85(src: &[u8], out: &mut [u8], limit: i64) -> i32 {
        unsafe {
            dr_pdf_decode_ascii85(
                src.as_ptr(),
                src.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
                limit,
            )
        }
    }

    unsafe fn callhex(src: &[u8], out: &mut [u8]) -> i32 {
        unsafe {
            dr_pdf_decode_asciihex(
                src.as_ptr(),
                src.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        }
    }

    #[test]
    fn ascii85_legacy_features_partial_groups_and_sizing() {
        let mut bytes = [0u8; 16];
        assert_eq!(unsafe { call85(b"z \t\r\n\x0c\0", &mut bytes, 4) }, 4);
        assert_eq!(&bytes[..4], &[0, 0, 0, 0]);
        assert_eq!(
            unsafe { call85(b"87cURD_*#TDfTZ)+T~ignored", &mut bytes, 16) },
            13
        );
        assert_eq!(&bytes[..13], b"Hello, world!");
        for (encoded, expected_len) in [(b"!".as_slice(), 0), (b"!!", 1), (b"!!!", 2), (b"!!!!", 3)]
        {
            assert_eq!(unsafe { call85(encoded, &mut bytes, 16) }, expected_len);
        }
        let size = unsafe {
            dr_pdf_decode_ascii85(
                b"87cURD_*#TDfTZ)+T".as_ptr(),
                17,
                std::ptr::null_mut(),
                0,
                32,
            )
        };
        assert_eq!(size, 13);
        assert_eq!(
            unsafe { call85(b"87cURD_*#TDfTZ)+T", &mut bytes, 32) },
            size
        );
    }

    #[test]
    fn ascii85_differentiated_errors_and_tiny_limit() {
        let mut bytes = [0xCC; 8];
        assert_eq!(unsafe { call85(b"!x", &mut bytes, 8) }, INVALID_ASCII85);
        assert_eq!(
            unsafe { call85(b"!z", &mut bytes, 8) },
            ASCII85_ZERO_IN_TUPLE
        );
        assert_eq!(
            unsafe { call85(b"uuuuu", &mut bytes, 8) },
            ASCII85_TUPLE_OVERFLOW
        );
        assert_eq!(unsafe { call85(b"z", &mut bytes, 3) }, ASCII85_LIMIT);
        assert_eq!(unsafe { call85(b"z", &mut bytes[..3], 8) }, ARGUMENT_ERROR);
        assert_eq!(bytes, [0, 0, 0, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC]);
        assert_eq!(
            unsafe { dr_pdf_decode_ascii85(std::ptr::null(), 0, std::ptr::null_mut(), 0, 0) },
            0
        );
        assert_eq!(
            unsafe { dr_pdf_decode_ascii85(b"z".as_ptr(), 1, std::ptr::null_mut(), 0, 3) },
            ASCII85_LIMIT
        );
    }

    #[test]
    fn asciihex_permissive_nibbles_terminator_and_sizing() {
        let mut bytes = [0xCC; 8];
        assert_eq!(unsafe { callhex(b" A!b cD >ff", &mut bytes) }, 2);
        assert_eq!(&bytes[..2], &[0xAB, 0xCD]);
        assert_eq!(unsafe { callhex(b"f", &mut bytes) }, 1);
        assert_eq!(bytes[0], 0xF0);
        assert_eq!(unsafe { callhex(b">", &mut bytes) }, 0);
        assert_eq!(
            unsafe { dr_pdf_decode_asciihex(b"1234".as_ptr(), 4, std::ptr::null_mut(), 0) },
            2
        );
        assert_eq!(unsafe { callhex(b"1234", &mut bytes) }, 2);
        assert_eq!(unsafe { callhex(b"1234", &mut bytes[..1]) }, ARGUMENT_ERROR);
    }

    #[test]
    fn output_guard_bytes_survive_success() {
        let mut guarded = [0xA5, 0, 0, 0x5A];
        assert_eq!(
            unsafe { dr_pdf_decode_asciihex(b"4142".as_ptr(), 4, guarded[1..3].as_mut_ptr(), 2) },
            2
        );
        assert_eq!(guarded, [0xA5, b'A', b'B', 0x5A]);
    }
}
