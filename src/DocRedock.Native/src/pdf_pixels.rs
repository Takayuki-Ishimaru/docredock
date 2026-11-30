//! Interleaved PDF raster operations.

/// One palette entry is an RGB triple.
const PALETTE_ENTRY: usize = 3;
const ORIENTATION_SWAP: i32 = 1;
const ORIENTATION_REVERSE_X: i32 = 2;
const ORIENTATION_REVERSE_Y: i32 = 4;

/// Appends alpha to each grayscale or RGB pixel. When a palette is present, one-channel
/// indexes are clamped to its last complete entry and expanded into RGBA.
///
/// # Safety
/// For a positive pixel count, `data` and `alpha` must be readable for
/// `pixels * channels` and `pixels` bytes respectively. A nonempty palette must
/// address `palette_len` readable bytes. `output` must be writable for `pixels`
/// times the output channel count (four for indexed pictures, otherwise `channels + 1`),
/// and must not overlap any input buffer.
#[no_mangle]
pub unsafe extern "C" fn dr_pdf_attach_alpha(
    data: *const u8,
    alpha: *const u8,
    palette: *const u8,
    palette_len: i32,
    output: *mut u8,
    pixels: i32,
    channels: i32,
) -> i32 {
    if pixels < 0 || palette_len < 0 {
        return -1;
    }
    if channels != 1 && channels != 3 {
        return -1;
    }
    let indexed = palette_len > 0;
    if indexed && channels != 1 {
        return -1;
    }
    let entries = if indexed {
        let entries = (palette_len as usize) / PALETTE_ENTRY;
        if entries == 0 {
            return -1;
        }
        entries
    } else {
        0
    };
    let out_channels = if indexed { 4 } else { channels as usize + 1 };
    let pixels = pixels as usize;
    let data_len = match pixels.checked_mul(channels as usize) {
        Some(len) if len <= isize::MAX as usize => len,
        _ => return -1,
    };
    let output_len = match pixels.checked_mul(out_channels) {
        Some(len) if len <= isize::MAX as usize => len,
        _ => return -1,
    };
    if pixels == 0 {
        return 0;
    }
    if data.is_null() || alpha.is_null() || output.is_null() || (indexed && palette.is_null()) {
        return -1;
    }
    let data = unsafe { core::slice::from_raw_parts(data, data_len) };
    let alpha = unsafe { core::slice::from_raw_parts(alpha, pixels) };
    let palette = if indexed {
        unsafe { core::slice::from_raw_parts(palette, palette_len as usize) }
    } else {
        &[]
    };
    let output = unsafe { core::slice::from_raw_parts_mut(output, output_len) };
    let channels = channels as usize;
    let last_entry = entries.clamp(1, 256) - 1;
    for pixel in 0..pixels {
        let source = &data[pixel * channels..pixel * channels + channels];
        let target = pixel * out_channels;
        if indexed {
            let entry = source[0].min(last_entry as u8) as usize;
            output[target] = palette[entry * PALETTE_ENTRY];
            output[target + 1] = palette[entry * PALETTE_ENTRY + 1];
            output[target + 2] = palette[entry * PALETTE_ENTRY + 2];
        } else {
            output[target..target + channels].copy_from_slice(source);
        }
        output[target + out_channels - 1] = alpha[pixel];
    }
    0
}

/// Writes `width * height` pixels of `channels` bytes each into `output`, permuting and reversing
/// the axes as the orientation bits say: 1 swaps the axes, 2 reverses the upright picture's
/// horizontal axis, and 4 reverses its vertical axis.
///
/// # Safety
/// `data` must be readable and `output` writable for `width * height * channels` bytes each, and
/// the two buffers must not overlap.
#[no_mangle]
pub unsafe extern "C" fn dr_pdf_turn_pixels(
    data: *const u8,
    output: *mut u8,
    width: i32,
    height: i32,
    channels: i32,
    orientation: i32,
) -> i32 {
    if width < 0
        || height < 0
        || !(1..=4).contains(&channels)
        || orientation & !(ORIENTATION_SWAP | ORIENTATION_REVERSE_X | ORIENTATION_REVERSE_Y) != 0
    {
        return -1;
    }
    let (width, height) = (width as usize, height as usize);
    let channels = channels as usize;
    let length = match width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(channels))
    {
        Some(len) if len <= isize::MAX as usize => len,
        _ => return -1,
    };
    if length == 0 {
        return 0;
    }
    if data.is_null() || output.is_null() {
        return -1;
    }
    let data = unsafe { core::slice::from_raw_parts(data, length) };
    let output = unsafe { core::slice::from_raw_parts_mut(output, length) };
    let swap = orientation & ORIENTATION_SWAP != 0;
    let reverse_x = orientation & ORIENTATION_REVERSE_X != 0;
    let reverse_y = orientation & ORIENTATION_REVERSE_Y != 0;
    let (target_width, target_height) = if swap {
        (height, width)
    } else {
        (width, height)
    };
    for row in 0..target_height {
        for column in 0..target_width {
            let (source_row, source_column) = if swap {
                let source_row = if reverse_x {
                    height - 1 - column
                } else {
                    column
                };
                let source_column = if reverse_y { width - 1 - row } else { row };
                (source_row, source_column)
            } else {
                let source_column = if reverse_x {
                    width - 1 - column
                } else {
                    column
                };
                let source_row = if reverse_y { height - 1 - row } else { row };
                (source_row, source_column)
            };
            let source = (source_row * width + source_column) * channels;
            let target = (row * target_width + column) * channels;
            output[target..target + channels].copy_from_slice(&data[source..source + channels]);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::{dr_pdf_attach_alpha, dr_pdf_turn_pixels};

    fn attach(data: &[u8], alpha: &[u8], palette: &[u8], channels: i32) -> (i32, Vec<u8>) {
        let pixels = if channels > 0 {
            (data.len() / channels as usize) as i32
        } else {
            1
        };
        let mut output = vec![
            0u8;
            (pixels as usize)
                * if palette.is_empty() {
                    channels as usize + 1
                } else {
                    4
                }
        ];
        let code = unsafe {
            dr_pdf_attach_alpha(
                data.as_ptr(),
                alpha.as_ptr(),
                palette.as_ptr(),
                palette.len() as i32,
                output.as_mut_ptr(),
                pixels,
                channels,
            )
        };
        (code, output)
    }

    #[test]
    fn indexed_expands_with_clamp_and_alpha() {
        let palette = [10, 20, 30, 40, 50, 60];
        let (code, output) = attach(&[0, 1, 255], &[1, 2, 3], &palette, 1);
        assert_eq!(code, 0);
        assert_eq!(output, vec![10, 20, 30, 1, 40, 50, 60, 2, 40, 50, 60, 3]);
    }

    #[test]
    fn indexed_ignores_incomplete_trailing_palette_entry() {
        let palette = [1, 2, 3, 4, 5];
        let (code, output) = attach(&[0, 1, 200], &[9, 9, 9], &palette, 1);
        assert_eq!(code, 0);
        assert_eq!(output, vec![1, 2, 3, 9, 1, 2, 3, 9, 1, 2, 3, 9]);
    }

    #[test]
    fn grayscale_and_rgb_merge_alpha() {
        let (code, output) = attach(&[7, 8], &[100, 200], &[], 1);
        assert_eq!(code, 0);
        assert_eq!(output, vec![7, 100, 8, 200]);
        let (code, output) = attach(&[1, 2, 3, 4, 5, 6], &[70, 80], &[], 3);
        assert_eq!(code, 0);
        assert_eq!(output, vec![1, 2, 3, 70, 4, 5, 6, 80]);
    }

    #[test]
    fn turn_matches_reference_for_every_orientation() {
        let (width, height, channels) = (3usize, 2usize, 2usize);
        let data: Vec<u8> = (0..width * height)
            .flat_map(|p| [10 + p as u8, 100 + p as u8])
            .collect();
        for orientation in 0..8i32 {
            let swap = orientation & 1 != 0;
            let reverse_x = orientation & 2 != 0;
            let reverse_y = orientation & 4 != 0;
            let (target_width, target_height) = if swap {
                (height, width)
            } else {
                (width, height)
            };
            let mut expected = vec![0u8; data.len()];
            for row in 0..target_height {
                for column in 0..target_width {
                    let (source_row, source_column) = if swap {
                        (
                            if reverse_x {
                                height - 1 - column
                            } else {
                                column
                            },
                            if reverse_y { width - 1 - row } else { row },
                        )
                    } else {
                        (
                            if reverse_y { height - 1 - row } else { row },
                            if reverse_x {
                                width - 1 - column
                            } else {
                                column
                            },
                        )
                    };
                    let source = (source_row * width + source_column) * channels;
                    let target = (row * target_width + column) * channels;
                    expected[target..target + channels]
                        .copy_from_slice(&data[source..source + channels]);
                }
            }
            let mut output = vec![0u8; data.len()];
            let code = unsafe {
                dr_pdf_turn_pixels(
                    data.as_ptr(),
                    output.as_mut_ptr(),
                    width as i32,
                    height as i32,
                    channels as i32,
                    orientation,
                )
            };
            assert_eq!(code, 0, "orientation {orientation}");
            assert_eq!(output, expected, "orientation {orientation}");
        }
    }

    #[test]
    fn turn_rejects_invalid_arguments() {
        let data = [0u8; 4];
        let mut output = [0u8; 4];
        let mut run = |w, h, c, o| unsafe {
            dr_pdf_turn_pixels(data.as_ptr(), output.as_mut_ptr(), w, h, c, o)
        };
        assert_eq!(run(-1, 2, 1, 0), -1);
        assert_eq!(run(2, -1, 1, 0), -1);
        assert_eq!(run(2, 2, 0, 0), -1);
        assert_eq!(run(2, 2, 5, 0), -1);
        assert_eq!(run(2, 2, 1, 8), -1);
        assert_eq!(run(2, 2, 1, -1), -1);
        assert_eq!(run(i32::MAX, i32::MAX, 4, 0), -1);
        assert_eq!(
            unsafe { dr_pdf_turn_pixels(std::ptr::null(), output.as_mut_ptr(), 2, 2, 1, 0) },
            -1
        );
    }

    #[test]
    fn attach_rejects_invalid_arguments() {
        assert_eq!(attach(&[0], &[0], &[], 2).0, -1);
        assert_eq!(attach(&[0], &[0], &[], 0).0, -1);
        assert_eq!(attach(&[0, 0], &[0, 0], &[1, 2, 3], 3).0, -1);
        assert_eq!(attach(&[0], &[0], &[1, 2], 1).0, -1);
        let mut output = [0u8; 4];
        assert_eq!(
            unsafe {
                dr_pdf_attach_alpha(
                    std::ptr::null(),
                    [0u8; 1].as_ptr(),
                    std::ptr::null(),
                    0,
                    output.as_mut_ptr(),
                    1,
                    1,
                )
            },
            -1
        );
        assert_eq!(
            unsafe {
                dr_pdf_attach_alpha(
                    [0u8; 1].as_ptr(),
                    [0u8; 1].as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    1,
                    1,
                )
            },
            -1
        );
        assert_eq!(
            unsafe {
                dr_pdf_attach_alpha(
                    [0u8; 1].as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    output.as_mut_ptr(),
                    1,
                    1,
                )
            },
            -1
        );
        assert_eq!(
            unsafe {
                dr_pdf_attach_alpha(
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    -1,
                    std::ptr::null_mut(),
                    -1,
                    1,
                )
            },
            -1
        );
        assert_eq!(
            unsafe {
                dr_pdf_attach_alpha(
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    i32::MAX,
                    3,
                )
            },
            -1
        );
    }

    #[test]
    fn empty_runs_accept_null_buffers() {
        assert_eq!(
            unsafe {
                dr_pdf_attach_alpha(
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    0,
                    3,
                )
            },
            0
        );
        assert_eq!(
            unsafe { dr_pdf_turn_pixels(std::ptr::null(), std::ptr::null_mut(), 0, 5, 4, 7) },
            0
        );
    }
}
