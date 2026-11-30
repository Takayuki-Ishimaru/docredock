//! ISO-HDLC CRC-32 update with raw, uninverted state.

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0usize;
    while n < 256 {
        let mut crc = n as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[n] = crc;
        n += 1;
    }
    table
}
const TABLE: [u32; 256] = build_table();

/// Update a raw CRC-32 state; final inversion is the caller's responsibility.
///
/// # Safety
/// When `len` is positive and `bytes` is non-null, it must point to that
/// many readable bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn dr_crc32_update(state: u32, bytes: *const u8, len: i32) -> u32 {
    if len <= 0 || bytes.is_null() {
        return state;
    }
    let data = unsafe { std::slice::from_raw_parts(bytes, len as usize) };
    let mut crc = state;
    for &byte in data {
        crc = TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_and_incremental_vectors() {
        let text = b"123456789";
        let crc =
            unsafe { dr_crc32_update(0xffff_ffff, text.as_ptr(), text.len() as i32) } ^ 0xffff_ffff;
        assert_eq!(crc, 0xcbf4_3926);
        let split = unsafe { dr_crc32_update(0xffff_ffff, text[..4].as_ptr(), 4) };
        let split = unsafe { dr_crc32_update(split, text[4..].as_ptr(), 5) } ^ 0xffff_ffff;
        assert_eq!(split, crc);
    }
    #[test]
    fn null_and_nonpositive_preserve_state() {
        assert_eq!(unsafe { dr_crc32_update(7, std::ptr::null(), 5) }, 7);
        assert_eq!(unsafe { dr_crc32_update(7, std::ptr::null(), 0) }, 7);
        assert_eq!(unsafe { dr_crc32_update(7, std::ptr::null(), -1) }, 7);
    }
}
