//! GLB sparse accessors: overlays sparse_count stored values, at strictly
//! increasing indices, onto a base accessor. Ranges are exact buffer-view
//! slices; byte offsets, alignment, and buffer bounds are the caller's job.

const COMPONENT_UNSIGNED_BYTE: u32 = 5121;
const COMPONENT_UNSIGNED_SHORT: u32 = 5123;
const COMPONENT_UNSIGNED_INT: u32 = 5125;

pub(super) fn index_width(component_type: u32) -> Option<usize> {
    match component_type {
        COMPONENT_UNSIGNED_BYTE => Some(1),
        COMPONENT_UNSIGNED_SHORT => Some(2),
        COMPONENT_UNSIGNED_INT => Some(4),
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub(super) struct Sparse<'a> {
    indices: &'a [u8],
    values: &'a [u8],
    index_width: usize,
    element_width: usize,
    sparse_count: usize,
}

impl<'a> Sparse<'a> {
    pub(super) fn new(
        indices: &'a [u8],
        component_type: u32,
        values: &'a [u8],
        element_width: usize,
        sparse_count: usize,
        base_count: usize,
    ) -> Option<Self> {
        let sparse = Self::from_ordered_indices(
            indices,
            component_type,
            values,
            element_width,
            sparse_count,
            base_count,
        )?;
        let mut previous = None;
        for position in 0..sparse_count {
            let index = decode(indices, position, sparse.index_width)?;
            if index >= base_count {
                return None;
            }
            if previous.is_some_and(|previous| index <= previous) {
                return None;
            }
            previous = Some(index);
        }
        Some(sparse)
    }

    /// For callers that already validated order and bounds for these exact
    /// bytes (Document.range); skips the O(count) scan `new` performs.
    pub(super) fn from_ordered_indices(
        indices: &'a [u8],
        component_type: u32,
        values: &'a [u8],
        element_width: usize,
        sparse_count: usize,
        base_count: usize,
    ) -> Option<Self> {
        if sparse_count == 0 || sparse_count > base_count || element_width == 0 {
            return None;
        }
        let index_width = index_width(component_type)?;
        let index_bytes = sparse_count.checked_mul(index_width)?;
        let value_bytes = sparse_count.checked_mul(element_width)?;
        if indices.len() != index_bytes || values.len() != value_bytes {
            return None;
        }
        Some(Self {
            indices,
            values,
            index_width,
            element_width,
            sparse_count,
        })
    }

    pub(super) fn get(&self, index: usize) -> Option<&'a [u8]> {
        let mut low = 0usize;
        let mut high = self.sparse_count;
        while low < high {
            let middle = low + (high - low) / 2;
            let stored = decode(self.indices, middle, self.index_width)?;
            if stored == index {
                let start = middle * self.element_width;
                return self.values.get(start..start + self.element_width);
            }
            if stored < index {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        None
    }
}

fn decode(indices: &[u8], position: usize, width: usize) -> Option<usize> {
    let start = position.checked_mul(width)?;
    let bytes = indices.get(start..start.checked_add(width)?)?;
    let value = match width {
        1 => bytes[0] as u32,
        2 => u16::from_le_bytes([bytes[0], bytes[1]]) as u32,
        4 => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        _ => return None,
    };
    usize::try_from(value).ok()
}

#[cfg(test)]
mod tests {
    use super::{index_width, Sparse};

    fn widths() {
        assert_eq!(index_width(5121), Some(1));
        assert_eq!(index_width(5123), Some(2));
        assert_eq!(index_width(5125), Some(4));
        assert_eq!(index_width(5120), None);
        assert_eq!(index_width(5122), None);
        assert_eq!(index_width(5124), None);
        assert_eq!(index_width(5126), None);
    }

    fn rejects() {
        let values = [0u8; 8];
        let build = |indices: &[u8], ctype, values: &[u8], ew, sc, bc| {
            Sparse::new(indices, ctype, values, ew, sc, bc).is_some()
        };
        assert!(!build(&[0], 5120, &values, 2, 1, 4));
        assert!(!build(&[0], 5126, &values, 2, 1, 4));
        assert!(!build(&[0], 5121, &values, 2, 0, 4));
        assert!(!build(&[0], 5121, &values, 2, 5, 4));
        assert!(!build(&[0], 5121, &values, 0, 1, 4));
        assert!(!build(&[], 5121, &values, 2, 1, 4));
        assert!(!build(&[0, 1], 5121, &values, 2, 1, 4));
        assert!(!build(&[0], 5121, &[0; 1], 2, 1, 4));
        assert!(!build(&[0], 5121, &[0; 3], 2, 1, 4));
        assert!(!build(&[0], 5125, &values, 2, usize::MAX, usize::MAX));
        assert!(!build(&[0, 1], 5121, &values, usize::MAX, 2, 4));
        assert!(!build(&[1, 1], 5121, &[0; 4], 2, 2, 4));
        assert!(!build(&[2, 1], 5121, &[0; 4], 2, 2, 4));
        assert!(!build(&[4], 5121, &[0; 2], 2, 1, 4));
        assert!(!build(&[0xff], 5121, &[0; 2], 2, 1, 200));
        assert!(!build(
            &[0x00, 0x00, 0x00, 0x80],
            5125,
            &[0; 2],
            2,
            1,
            0x7fff_ffff
        ));
    }

    fn lookup() {
        let values = [10, 11, 20, 21];
        let s = Sparse::new(&[2, 5], 5121, &values, 2, 2, 8).unwrap();
        assert_eq!(s.get(0), None);
        assert_eq!(s.get(2), Some(&values[0..2]));
        assert_eq!(s.get(3), None);
        assert_eq!(s.get(5), Some(&values[2..4]));
        assert_eq!(s.get(7), None);
        assert_eq!(s.get(8), None);
        assert_eq!(s.get(usize::MAX), None);

        let s = Sparse::new(&[0x02, 0x00, 0xff, 0xff], 5123, &values, 2, 2, 0x1_0000).unwrap();
        assert_eq!(s.get(0), None);
        assert_eq!(s.get(2), Some(&values[0..2]));
        assert_eq!(s.get(0xffff), Some(&values[2..4]));
        assert_eq!(s.get(0x1_0000), None);

        let s = Sparse::new(
            &[0x01, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0x7f],
            5125,
            &values,
            2,
            2,
            0x8000_0000,
        )
        .unwrap();
        assert_eq!(s.get(0), None);
        assert_eq!(s.get(1), Some(&values[0..2]));
        assert_eq!(s.get(0x7fff_ffff), Some(&values[2..4]));
        assert_eq!(s.get(0x8000_0000), None);
    }

    fn ordered_shortcut() {
        let values = [20, 50, 70, 100, 140];
        let indices = [2, 5, 7, 10, 14];
        let verified = Sparse::new(&indices, 5121, &values, 1, 5, 15).unwrap();
        let cached = Sparse::from_ordered_indices(&indices, 5121, &values, 1, 5, 15).unwrap();
        for (slot, index) in indices.into_iter().map(usize::from).enumerate() {
            let expected = Some(&values[slot..slot + 1]);
            assert_eq!(verified.get(index), expected);
            assert_eq!(cached.get(index), expected);
        }
        assert!(cached.get(11).is_none());
        assert!(Sparse::from_ordered_indices(&indices, 5121, &values[..4], 1, 5, 15).is_none());
    }

    #[test]
    fn sparse_accessor_contract() {
        widths();
        rejects();
        lookup();
        ordered_shortcut();
    }
}
