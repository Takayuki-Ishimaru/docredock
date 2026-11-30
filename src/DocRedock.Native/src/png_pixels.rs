//! Expansion of decoded PNG samples.

/// Expands `pixel_count` decoded 8-bit PNG `samples` (unfiltered scanline data, one of the
/// supported color types) into `output`.
///
/// Buffer contract: `samples` holds exactly `pixel_count * bytes_per_pixel(color_type)` bytes
/// (1, 3, 1, 2, or 4 for color types 0, 2, 3, 4, 6) and `output` exactly
/// `pixel_count * output_channels` bytes, where `output_channels` is 3 (RGB composited onto
/// white, matching `PngRasterImage.OnWhite`) or 4 (straight RGBA). `palette` holds
/// `palette_len` bytes of RGB triples and `transparency` `transparency_len` bytes of the PNG
/// tRNS chunk.
///
/// Returns 0 on success, -1 for invalid lengths, pointers, color types, or channel counts, and
/// -2 when an indexed pixel references a palette index without a complete RGB triple (in that
/// case `output` may already hold earlier pixels; the caller discards them).
///
/// # Safety
/// For each nonempty input region, its pointer must address the specified number
/// of readable bytes. The output must address the specified number of writable bytes
/// and must not overlap any input. Empty regions allow null pointers.
#[no_mangle]
pub unsafe extern "C" fn dr_png_expand_pixels(
    samples: *const u8,
    pixel_count: i32,
    color_type: i32,
    palette: *const u8,
    palette_len: i32,
    transparency: *const u8,
    transparency_len: i32,
    output: *mut u8,
    output_channels: i32,
) -> i32 {
    let bpp = match color_type {
        0 | 3 => 1usize,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return -1,
    };
    if output_channels != 3 && output_channels != 4 {
        return -1;
    }
    let Ok(count) = usize::try_from(pixel_count) else {
        return -1;
    };
    let Some(samples_len) = byte_count(count, bpp) else {
        return -1;
    };
    let Some(output_len) = byte_count(count, output_channels as usize) else {
        return -1;
    };
    if samples.is_null() && samples_len != 0 {
        return -1;
    }
    if output.is_null() && output_len != 0 {
        return -1;
    }
    let Ok(palette_len) = usize::try_from(palette_len) else {
        return -1;
    };
    if palette.is_null() && palette_len != 0 {
        return -1;
    }
    let Ok(transparency_len) = usize::try_from(transparency_len) else {
        return -1;
    };
    if transparency.is_null() && transparency_len != 0 {
        return -1;
    }

    let src = unsafe { raw_slice(samples, samples_len) };
    let dst = unsafe { raw_slice_mut(output, output_len) };
    let pal = unsafe { raw_slice(palette, palette_len) };
    let trns = unsafe { raw_slice(transparency, transparency_len) };
    let gray_key = if trns.len() >= 2 { Some(trns[1]) } else { None };
    let rgb_key = if trns.len() >= 6 {
        Some((trns[1], trns[3], trns[5]))
    } else {
        None
    };

    if color_type == 6 && output_channels == 4 {
        dst.copy_from_slice(src);
        return 0;
    }
    if color_type == 2 && output_channels == 3 && rgb_key.is_none() {
        dst.copy_from_slice(src);
        return 0;
    }

    let channels = output_channels as usize;
    for (pixel, out) in src.chunks_exact(bpp).zip(dst.chunks_exact_mut(channels)) {
        let (r, g, b, a) = match color_type {
            0 => {
                let v = pixel[0];
                let a = if gray_key == Some(v) { 0 } else { 255 };
                (v, v, v, a)
            }
            2 => {
                let (r, g, b) = (pixel[0], pixel[1], pixel[2]);
                let a = if rgb_key == Some((r, g, b)) { 0 } else { 255 };
                (r, g, b, a)
            }
            3 => {
                let index = pixel[0] as usize;
                if index * 3 + 2 >= pal.len() {
                    return -2;
                }
                let a = match trns.get(index) {
                    Some(&v) => v,
                    None => 255,
                };
                (pal[index * 3], pal[index * 3 + 1], pal[index * 3 + 2], a)
            }
            4 => (pixel[0], pixel[0], pixel[0], pixel[1]),
            _ => (pixel[0], pixel[1], pixel[2], pixel[3]),
        };
        if output_channels == 4 {
            out[0] = r;
            out[1] = g;
            out[2] = b;
            out[3] = a;
        } else {
            out[0] = on_white(r, a);
            out[1] = on_white(g, a);
            out[2] = on_white(b, a);
        }
    }
    0
}

fn byte_count(pixels: usize, channels: usize) -> Option<usize> {
    pixels
        .checked_mul(channels)
        .filter(|&n| n <= isize::MAX as usize)
}

/// Composites one 8-bit component onto white with the same rounding as
/// `PngRasterImage.OnWhite`: explicit alpha 0 yields 255 and alpha 255 yields the component.
fn on_white(component: u8, alpha: u8) -> u8 {
    ((component as u32 * alpha as u32 + 255 * (255 - alpha as u32) + 127) / 255) as u8
}

/// `slice::from_raw_parts` forbids null pointers even for length 0; callers guarantee a null
/// pointer only ever arrives with a zero length.
unsafe fn raw_slice<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

unsafe fn raw_slice_mut<'a>(ptr: *mut u8, len: usize) -> &'a mut [u8] {
    if ptr.is_null() {
        &mut []
    } else {
        unsafe { std::slice::from_raw_parts_mut(ptr, len) }
    }
}

#[cfg(test)]
mod tests {
    use super::dr_png_expand_pixels;

    fn expand(
        samples: &[u8],
        color_type: i32,
        palette: &[u8],
        transparency: &[u8],
        channels: i32,
    ) -> (i32, Vec<u8>) {
        let mut out =
            vec![0xAAu8; samples.len() / pixel_bytes(color_type).max(1) * channels as usize];
        let code = unsafe {
            dr_png_expand_pixels(
                samples.as_ptr(),
                samples.len() as i32 / pixel_bytes(color_type) as i32,
                color_type,
                palette.as_ptr(),
                palette.len() as i32,
                transparency.as_ptr(),
                transparency.len() as i32,
                out.as_mut_ptr(),
                channels,
            )
        };
        (code, out)
    }

    fn pixel_bytes(color_type: i32) -> usize {
        match color_type {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        }
    }

    #[test]
    fn gray_both_modes() {
        let (code, out) = expand(&[0x80, 0xFF], 0, &[], &[], 3);
        assert_eq!((code, out), (0, vec![0x80, 0x80, 0x80, 0xFF, 0xFF, 0xFF]));
        let (code, out) = expand(&[0x80], 0, &[], &[], 4);
        assert_eq!((code, out), (0, vec![0x80, 0x80, 0x80, 0xFF]));
    }

    #[test]
    fn gray_key_transparency() {
        // tRNS for gray: high byte at 0, low byte at 1; only the low byte is compared.
        let (code, out) = expand(&[0x80, 0x81], 0, &[], &[0x00, 0x80], 3);
        assert_eq!((code, out), (0, vec![0xFF, 0xFF, 0xFF, 0x81, 0x81, 0x81]));
        let (code, out) = expand(&[0x80], 0, &[], &[0x00, 0x80], 4);
        assert_eq!((code, out), (0, vec![0x80, 0x80, 0x80, 0x00]));
        // A one-byte table is too short to carry a key.
        let (code, out) = expand(&[0x80], 0, &[], &[0x80], 3);
        assert_eq!((code, out), (0, vec![0x80, 0x80, 0x80]));
    }

    #[test]
    fn rgb_both_modes() {
        let (code, out) = expand(&[10, 20, 30, 40, 50, 60], 2, &[], &[], 3);
        assert_eq!((code, out), (0, vec![10, 20, 30, 40, 50, 60]));
        let (code, out) = expand(&[10, 20, 30], 2, &[], &[], 4);
        assert_eq!((code, out), (0, vec![10, 20, 30, 255]));
    }

    #[test]
    fn rgb_key_transparency() {
        let key = [0x00, 0x10, 0x00, 0x20, 0x00, 0x30];
        let (code, out) = expand(&[0x10, 0x20, 0x30, 1, 2, 3], 2, &[], &key, 3);
        assert_eq!((code, out), (0, vec![0xFF, 0xFF, 0xFF, 1, 2, 3]));
        let (code, out) = expand(&[0x10, 0x20, 0x30], 2, &[], &key, 4);
        assert_eq!((code, out), (0, vec![0x10, 0x20, 0x30, 0x00]));
        // Five bytes cannot carry a full RGB key.
        let (code, out) = expand(&[0x10, 0x20, 0x30], 2, &[], &key[..5], 3);
        assert_eq!((code, out), (0, vec![0x10, 0x20, 0x30]));
    }

    #[test]
    fn indexed_both_modes_and_alpha_table() {
        let pal = [1, 2, 3, 4, 5, 6];
        let (code, out) = expand(&[1, 0], 3, &pal, &[], 3);
        assert_eq!((code, out), (0, vec![4, 5, 6, 1, 2, 3]));
        let (code, out) = expand(&[0, 1], 3, &pal, &[7, 0], 4);
        assert_eq!((code, out), (0, vec![1, 2, 3, 7, 4, 5, 6, 0]));
        // Index past the transparency table keeps alpha 255; a trailing incomplete triple is not usable.
        let (code, out) = expand(&[1], 3, &pal, &[7], 4);
        assert_eq!((code, out), (0, vec![4, 5, 6, 255]));
        let (code, _) = expand(&[1], 3, &[1, 2, 3, 4], &[], 3);
        assert_eq!(code, -2);
        let (code, _) = expand(&[0], 3, &[], &[], 3);
        assert_eq!(code, -2);
    }

    #[test]
    fn gray_alpha_and_rgba() {
        let (code, out) = expand(&[0x80, 0x7F], 4, &[], &[], 3);
        // on_white(0x80, 0x7F) = (128*127 + 255*128 + 127) / 255 = 192.
        assert_eq!((code, out), (0, vec![192, 192, 192]));
        let (code, out) = expand(&[0x80, 0x7F], 4, &[], &[], 4);
        assert_eq!((code, out), (0, vec![0x80, 0x80, 0x80, 0x7F]));
        let (code, out) = expand(&[1, 2, 3, 4], 6, &[], &[], 3);
        assert_eq!((code, out), (0, vec![251, 251, 251]));
        let (code, out) = expand(&[1, 2, 3, 0], 6, &[], &[], 4);
        assert_eq!((code, out), (0, vec![1, 2, 3, 0]));
    }

    #[test]
    fn length_and_argument_errors() {
        let (code, _) = expand(&[1, 2, 3, 4], 1, &[], &[], 3);
        assert_eq!(code, -1);
        let (code, _) = expand(&[1, 2, 3, 4], 5, &[], &[], 3);
        assert_eq!(code, -1);
        let (code, _) = expand(&[1, 2, 3, 4], 7, &[], &[], 4);
        assert_eq!(code, -1);
        let (code, _) = expand(&[1, 2, 3], 0, &[], &[], 2);
        assert_eq!(code, -1);
        let (code, _) = expand(&[1, 2, 3], 0, &[], &[], 5);
        assert_eq!(code, -1);
        assert_eq!(super::byte_count(usize::MAX, 2), None);
    }

    #[test]
    fn null_and_empty() {
        let mut out = [0xAAu8; 4];
        let code = unsafe {
            dr_png_expand_pixels(
                std::ptr::null(),
                0,
                6,
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                out.as_mut_ptr(),
                4,
            )
        };
        assert_eq!(code, 0);
        assert_eq!(out, [0xAA; 4]);
        let samples = [1u8, 2, 3, 4];
        let code = unsafe {
            dr_png_expand_pixels(
                samples.as_ptr(),
                1,
                6,
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                4,
            )
        };
        assert_eq!(code, -1);
        let code = unsafe {
            dr_png_expand_pixels(
                std::ptr::null(),
                1,
                6,
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                out.as_mut_ptr(),
                4,
            )
        };
        assert_eq!(code, -1);
        let code = unsafe {
            dr_png_expand_pixels(
                samples.as_ptr(),
                1,
                6,
                std::ptr::null(),
                3,
                std::ptr::null(),
                0,
                out.as_mut_ptr(),
                4,
            )
        };
        assert_eq!(code, -1);
        let code = unsafe {
            dr_png_expand_pixels(
                samples.as_ptr(),
                1,
                6,
                std::ptr::null(),
                0,
                std::ptr::null(),
                1,
                out.as_mut_ptr(),
                4,
            )
        };
        assert_eq!(code, -1);
        let code = unsafe {
            dr_png_expand_pixels(
                samples.as_ptr(),
                -1,
                6,
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                out.as_mut_ptr(),
                4,
            )
        };
        assert_eq!(code, -1);
    }
}
