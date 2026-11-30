//! Pure arithmetic for blending glTF morph target deltas into base vertex
//! attributes. Accessor reads stay with the caller.

pub(super) fn blend<const N: usize>(
    base: [f64; N],
    deltas: impl IntoIterator<Item = (f64, [f64; N])>,
) -> Option<[f64; N]> {
    if !base.iter().all(|value| value.is_finite()) {
        return None;
    }
    let mut value = base;
    for (weight, delta) in deltas {
        if !weight.is_finite() || !delta.iter().all(|component| component.is_finite()) {
            return None;
        }
        for (value, component) in value.iter_mut().zip(delta) {
            let sum = *value + weight * component;
            if !sum.is_finite() {
                return None;
            }
            *value = sum;
        }
    }
    Some(value)
}

pub(super) fn vertex_color(
    base: [f64; 4],
    deltas: impl IntoIterator<Item = (f64, [f64; 4])>,
) -> Option<[f64; 4]> {
    if !base.iter().all(|channel| (0.0..=1.0).contains(channel)) {
        return None;
    }
    let color = blend(base, deltas)?;
    Some(color.map(|channel| channel.clamp(0.0, 1.0)))
}

#[cfg(test)]
mod tests {
    use super::{blend, vertex_color};

    #[test]
    fn uv_deltas_apply_signed_in_order() {
        let uv = blend([0.5, 0.25], [(2.0, [0.1, -0.05]), (-0.5, [0.2, 0.4])]);
        let [u, v] = uv.unwrap();
        assert!((u - (0.5 + 2.0 * 0.1 - 0.5 * 0.2)).abs() < 1e-12);
        assert!((v - (0.25 + 2.0 * -0.05 - 0.5 * 0.4)).abs() < 1e-12);
    }

    #[test]
    fn empty_deltas_return_base() {
        assert_eq!(blend([1.0, 2.0], []), Some([1.0, 2.0]));
        assert_eq!(
            vertex_color([0.0, 0.5, 1.0, 1.0], []),
            Some([0.0, 0.5, 1.0, 1.0])
        );
    }

    #[test]
    fn vertex_color_clamps_only_after_the_completed_sum() {
        let cancelling = [(1.0, [0.5, 0.0, 0.0, 0.0]), (-1.0, [0.5, 0.0, 0.0, 0.0])];
        assert_eq!(
            vertex_color([0.75, 0.0, 1.0, 0.5], cancelling),
            Some([0.75, 0.0, 1.0, 0.5])
        );
        let below = [(1.0, [-0.5, 0.0, 0.0, 0.0])];
        assert_eq!(
            vertex_color([0.1, 0.0, 1.0, 0.5], below),
            Some([0.0, 0.0, 1.0, 0.5])
        );
    }

    #[test]
    fn vec3_delta_alpha_zero_preserves_base_alpha() {
        let color = vertex_color([0.2, 0.4, 0.6, 1.0], [(1.5, [0.1, -0.2, 0.3, 0.0])]);
        assert_eq!(color.map(|[_, _, _, alpha]| alpha), Some(1.0));
    }

    #[test]
    fn malformed_bases_are_rejected() {
        assert_eq!(blend([f64::NAN, 0.0], []), None);
        assert_eq!(blend([0.0; 2], [(1.0, [f64::INFINITY, 0.0])]), None);
        assert_eq!(vertex_color([-0.1, 0.0, 0.0, 0.0], []), None);
        assert_eq!(vertex_color([0.0, 0.0, 0.0, 1.000_000_1], []), None);
    }

    #[test]
    fn nonfinite_weights_and_deltas_are_rejected_even_at_zero_weight() {
        assert_eq!(blend([0.0], [(f64::NAN, [1.0; 1])]), None);
        assert_eq!(blend([0.0], [(0.0, [f64::INFINITY; 1])]), None);
        assert_eq!(
            vertex_color([0.5; 4], [(0.0, [f64::NAN, 0.0, 0.0, 0.0])]),
            None
        );
    }

    #[test]
    fn overflowed_products_and_accumulations_are_rejected() {
        assert_eq!(blend([0.0], [(10.0, [f64::MAX; 1])]), None);
        assert_eq!(blend([f64::MAX], [(1.0, [f64::MAX; 1])]), None);
        assert_eq!(
            vertex_color([0.5; 4], [(2.0, [f64::MAX, 0.0, 0.0, 0.0])]),
            None
        );
    }
}
