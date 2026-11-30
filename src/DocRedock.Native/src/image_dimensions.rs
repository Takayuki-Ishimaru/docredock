use std::slice;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Returns the width in the high 32 bits and the height in the low 32 bits.
/// Zero indicates an unrecognized header or dimensions outside the positive i32 range.
///
/// # Safety
/// For a positive length, a non-null pointer must address that many readable bytes.
#[no_mangle]
pub unsafe extern "C" fn dr_image_dimensions(bytes: *const u8, len: i32) -> u64 {
    if len <= 0 || bytes.is_null() {
        return 0;
    }
    let bytes = unsafe { slice::from_raw_parts(bytes, len as usize) };
    match dimensions(bytes) {
        Some((w, h)) if w > 0 && h > 0 && w <= i32::MAX as u32 && h <= i32::MAX as u32 => {
            (u64::from(w) << 32) | u64::from(h)
        }
        _ => 0,
    }
}

pub(crate) fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && bytes.starts_with(PNG_SIGNATURE) && &bytes[12..16] == b"IHDR" {
        return Some((u32_be(&bytes[16..20]), u32_be(&bytes[20..24])));
    }
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some((u16_le(&bytes[6..8]), u16_le(&bytes[8..10])));
    }
    if bytes.len() >= 22 && bytes.starts_with(b"BM") {
        return bmp_dimensions(bytes);
    }
    if let Some(segments) = bytes.strip_prefix(&[0xff, 0xd8]) {
        return jpeg_dimensions(segments);
    }
    None
}

fn bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let size = u32::from_le_bytes(bytes[14..18].try_into().ok()?);
    if size == 12 {
        return Some((u16_le(&bytes[18..20]), u16_le(&bytes[20..22])));
    }
    if size < 40 || bytes.len() < 26 {
        return None;
    }
    let width = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
    let height = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
    // A negative height marks a top-down bitmap.
    Some((u32::try_from(width).ok()?, height.checked_abs()? as u32))
}

fn jpeg_dimensions(mut bytes: &[u8]) -> Option<(u32, u32)> {
    while let [0xff, marker, hi, lo, ..] = bytes {
        match marker {
            0xff => bytes = &bytes[1..],
            0x01 | 0xd0..=0xd7 => bytes = &bytes[2..],
            0xd9 | 0xda => return None,
            _ => {
                let length = u16::from_be_bytes([*hi, *lo]) as usize;
                if length < 2 {
                    return None;
                }
                // C4, C8 and CC within the SOF range have other meanings.
                if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                    let frame = bytes.get(..9)?;
                    let height = u16::from_be_bytes([frame[5], frame[6]]);
                    let width = u16::from_be_bytes([frame[7], frame[8]]);
                    return Some((width.into(), height.into()));
                }
                bytes = bytes.get(2 + length..)?;
            }
        }
    }
    None
}

fn u32_be(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn u16_le(bytes: &[u8]) -> u32 {
    u16::from_le_bytes([bytes[0], bytes[1]]).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_supported_headers() {
        let mut bmp = [0; 26];
        bmp[..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&3i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-7i32).to_le_bytes());
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x03\x00\x00\x00\x07";
        let jpeg = b"\xff\xd8\xff\xff\xd0\xff\xc4\x00\x02\xff\xc2\x00\x02\x08\x00\x07\x00\x03";
        for bytes in [&bmp[..], png, jpeg, b"GIF89a\x03\x00\x07\x00"] {
            assert_eq!(
                unsafe { dr_image_dimensions(bytes.as_ptr(), bytes.len() as i32) },
                (3 << 32) | 7
            );
        }
    }

    #[test]
    fn rejects_unknown_dimensions_and_truncation() {
        let jpg = b"\xff\xd8\xff\xc0\x00\x0b\x08\x00\x08\x00\x01";
        for n in 0..jpg.len() {
            assert_eq!(unsafe { dr_image_dimensions(jpg.as_ptr(), n as i32) }, 0);
        }
        let gif = b"GIF87a\x00\x00\x0e\x00";
        assert_eq!(
            unsafe { dr_image_dimensions(gif.as_ptr(), gif.len() as i32) },
            0
        );
        assert_eq!(unsafe { dr_image_dimensions(std::ptr::null(), -1) }, 0);
    }
}
