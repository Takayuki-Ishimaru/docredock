//! PNG row filters exposed as a small C ABI.

#[inline]
fn paeth(left: u8, up: u8, upper_left: u8) -> u8 {
    let p = i32::from(left) + i32::from(up) - i32::from(upper_left);
    let dl = (p - i32::from(left)).abs();
    let du = (p - i32::from(up)).abs();
    let dul = (p - i32::from(upper_left)).abs();
    if dl <= du && dl <= dul {
        left
    } else if du <= dul {
        up
    } else {
        upper_left
    }
}

#[inline]
fn predict(filter: u8, left: u8, up: u8, upper_left: u8) -> u8 {
    match filter {
        0 => 0,
        1 => left,
        2 => up,
        3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
        _ => paeth(left, up, upper_left),
    }
}

#[inline]
fn residue(filter: u8, row: &[u8], prev: Option<&[u8]>, index: usize, bpp: usize) -> u8 {
    let prior = index.checked_sub(bpp);
    let left = prior.map_or(0, |j| row[j]);
    let up = prev.map_or(0, |p| p[index]);
    let upper_left = prev.zip(prior).map_or(0, |(p, j)| p[j]);
    row[index].wrapping_sub(predict(filter, left, up, upper_left))
}

/// Decode a filtered PNG row in place.
///
/// # Safety
/// A nonempty `row` must be initialized and writable for `len` bytes.
/// A non-null `previous` must be readable for `len` bytes and disjoint from `row`.
#[no_mangle]
pub unsafe extern "C" fn dr_png_unfilter_row(
    row: *mut u8,
    previous: *const u8,
    len: i32,
    bpp: i32,
    filter: i32,
) -> i32 {
    if len < 0 || bpp <= 0 || !(0..=4).contains(&filter) {
        return -1;
    }
    if len == 0 {
        return 0;
    }
    if row.is_null() {
        return -1;
    }
    if !previous.is_null() && previous == row.cast_const() {
        return -1;
    }
    let n = len as usize;
    let row = unsafe { std::slice::from_raw_parts_mut(row, n) };
    let prev = if previous.is_null() {
        None
    } else {
        Some(unsafe { std::slice::from_raw_parts(previous, n) })
    };
    let bpp = bpp as usize;
    for i in 0..n {
        let left = if i >= bpp { row[i - bpp] } else { 0 };
        let up = prev.map_or(0, |p| p[i]);
        let upper_left = if i >= bpp {
            prev.map_or(0, |p| p[i - bpp])
        } else {
            0
        };
        let predictor = predict(filter as u8, left, up, upper_left);
        row[i] = row[i].wrapping_add(predictor);
    }
    0
}

/// Select and write the lowest-score PNG filter.
///
/// # Safety
/// For a nonempty row, `current` and any non-null `previous` must be readable
/// for `len` bytes. The tagged output must address `len + 1` writable bytes
/// disjoint from both inputs.
#[no_mangle]
pub unsafe extern "C" fn dr_png_filter_row(
    current: *const u8,
    previous: *const u8,
    tagged_output: *mut u8,
    len: i32,
    bpp: i32,
) -> i32 {
    if len < 0 || bpp <= 0 || len as usize >= isize::MAX as usize {
        return -1;
    }
    if len == 0 {
        if tagged_output.is_null() {
            return -1;
        }
        unsafe {
            *tagged_output = 0;
        }
        return 0;
    }
    if current.is_null() || tagged_output.is_null() {
        return -1;
    }
    let n = len as usize;
    let cur = unsafe { std::slice::from_raw_parts(current, n) };
    let prev = if previous.is_null() {
        None
    } else {
        Some(unsafe { std::slice::from_raw_parts(previous, n) })
    };
    let out = unsafe { std::slice::from_raw_parts_mut(tagged_output, n + 1) };
    let bpp = bpp as usize;
    let mut best_score = u64::MAX;
    let mut best_filter = 0u8;
    for filter in 0u8..=4 {
        let mut score = 0u64;
        for i in 0..n {
            score += u64::from((residue(filter, cur, prev, i, bpp) as i8).unsigned_abs());
        }
        if score < best_score {
            best_score = score;
            best_filter = filter;
        }
        if score == 0 {
            break;
        }
    }
    out[0] = best_filter;
    for (index, byte) in out[1..].iter_mut().enumerate() {
        *byte = residue(best_filter, cur, prev, index, bpp);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_filters_round_trip() {
        let prev = [4, 200, 19, 72, 5, 90];
        let cur = [10, 11, 12, 13, 14, 15];
        for filter in 0..=4 {
            let mut encoded = Vec::new();
            for i in 0..cur.len() {
                let l = if i >= 2 { cur[i - 2] } else { 0 };
                let u = prev[i];
                let ul = if i >= 2 { prev[i - 2] } else { 0 };
                let p = match filter {
                    0 => 0,
                    1 => l,
                    2 => u,
                    3 => ((u16::from(l) + u16::from(u)) / 2) as u8,
                    _ => paeth(l, u, ul),
                };
                encoded.push(cur[i].wrapping_sub(p));
            }
            assert_eq!(
                unsafe { dr_png_unfilter_row(encoded.as_mut_ptr(), prev.as_ptr(), 6, 2, filter) },
                0
            );
            assert_eq!(encoded, cur);
        }
    }
    #[test]
    fn invalid_inputs_and_empty() {
        assert_eq!(
            unsafe { dr_png_unfilter_row(std::ptr::null_mut(), std::ptr::null(), 0, 1, 0) },
            0
        );
        assert_eq!(
            unsafe { dr_png_unfilter_row(std::ptr::null_mut(), std::ptr::null(), 1, 1, 0) },
            -1
        );
        assert_eq!(
            unsafe { dr_png_unfilter_row(std::ptr::null_mut(), std::ptr::null(), -1, 1, 0) },
            -1
        );
        assert_eq!(
            unsafe { dr_png_unfilter_row(std::ptr::null_mut(), std::ptr::null(), 1, 0, 0) },
            -1
        );
        assert_eq!(
            unsafe { dr_png_unfilter_row(std::ptr::null_mut(), std::ptr::null(), 1, 1, 5) },
            -1
        );
    }
    #[test]
    fn filter_round_trip_and_signed_magnitude() {
        let cur = [255u8, 1, 127, 128];
        let mut tagged = [0; 5];
        assert_eq!(
            unsafe { dr_png_filter_row(cur.as_ptr(), std::ptr::null(), tagged.as_mut_ptr(), 4, 1) },
            0
        );
        assert_eq!(tagged, [1, 255, 2, 126, 1]);
        let mut decoded = tagged[1..].to_vec();
        assert_eq!(
            unsafe {
                dr_png_unfilter_row(
                    decoded.as_mut_ptr(),
                    std::ptr::null(),
                    4,
                    1,
                    i32::from(tagged[0]),
                )
            },
            0
        );
        assert_eq!(decoded, cur);
        let mut zero = [9];
        assert_eq!(
            unsafe {
                dr_png_filter_row(std::ptr::null(), std::ptr::null(), zero.as_mut_ptr(), 0, 1)
            },
            0
        );
        assert_eq!(zero[0], 0);
    }
}

#[cfg(test)]
mod tie_tests {
    use super::paeth;

    #[test]
    fn paeth_ties_prefer_left() {
        assert_eq!(paeth(1, 1, 2), 1); // left and up tie
        assert_eq!(paeth(1, 2, 2), 1); // left and upper-left tie
    }
}
