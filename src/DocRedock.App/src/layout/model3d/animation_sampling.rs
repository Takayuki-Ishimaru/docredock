//! glTF 2.0 keyframe interpolation for animation samplers.
//!
//! Validates input accessor data (key times, component counts, quaternion
//! norms) and evaluates STEP, LINEAR, and CUBICSPLINE channels at a sample
//! time. Out-of-range times clamp to the endpoint key values.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Interpolation {
    Step,
    Linear,
    CubicSpline,
}

const QUAT_NORM_TOL: f64 = 1e-3;
const PARALLEL_EPS: f64 = 1e-6;

pub(super) const MAX_MORPH_TARGETS: usize = 16;

fn sample_count(time: f64, times: &[f64], interpolation: Interpolation) -> Option<usize> {
    if !time.is_finite()
        || times.is_empty()
        || times.iter().any(|&t| !t.is_finite() || t < 0.0)
        || times.windows(2).any(|keys| keys[0] >= keys[1])
    {
        return None;
    }
    if interpolation == Interpolation::CubicSpline {
        (times.len() >= 2).then_some(())?;
        times.len().checked_mul(3)
    } else {
        Some(times.len())
    }
}

/// Samples a morph-weight channel from a flat glTF accessor stream: for
/// STEP/LINEAR, `target_count` scalars per key; for CUBICSPLINE, in-tangents,
/// values, then out-tangents per key. Weights are signed and not clamped.
pub(super) fn sample_weights(
    time: f64,
    times: &[f64],
    values: &[f64],
    target_count: usize,
    interpolation: Interpolation,
) -> Option<Vec<f64>> {
    if !(1..=MAX_MORPH_TARGETS).contains(&target_count)
        || values.len() != sample_count(time, times, interpolation)?.checked_mul(target_count)?
        || values.iter().any(|v| !v.is_finite())
    {
        return None;
    }

    let key = times.partition_point(|&key| key <= time).saturating_sub(1);
    let cubic = interpolation == Interpolation::CubicSpline;
    let stride = if cubic {
        3 * target_count
    } else {
        target_count
    };
    let frame = |index: usize| &values[index * stride..][..stride];
    let start = frame(key);
    let n = target_count;
    if interpolation == Interpolation::Step || time <= times[0] || key == times.len() - 1 {
        return Some(if cubic {
            start[n..2 * n].to_vec()
        } else {
            start.to_vec()
        });
    }
    let end = frame(key + 1);
    let dt = times[key + 1] - times[key];
    let t = (time - times[key]) / dt;
    let mut out = vec![0.0f64; target_count];
    if cubic {
        hermite_slice(
            &start[n..2 * n],
            &start[2 * n..],
            &end[n..2 * n],
            &end[..n],
            t,
            dt,
            &mut out,
        );
    } else {
        lerp_slice(start, end, t, &mut out);
    }
    if out.iter().any(|&c| !c.is_finite()) {
        return None;
    }
    Some(out)
}

pub(super) fn sample<const N: usize>(
    time: f64,
    times: &[f64],
    values: &[[f64; N]],
    interpolation: Interpolation,
    quaternion: bool,
) -> Option<[f64; N]> {
    if values.len() != sample_count(time, times, interpolation)? {
        return None;
    }
    if quaternion && N != 4 {
        return None;
    }
    if values.iter().any(|v| v.iter().any(|&c| !c.is_finite())) {
        return None;
    }

    let mut out = if quaternion {
        let mut unit = values.to_vec();
        for (i, v) in unit.iter_mut().enumerate() {
            let is_value_key = interpolation != Interpolation::CubicSpline || i % 3 == 1;
            if !is_value_key {
                continue;
            }
            let n = norm4(v);
            if n == 0.0 || (n - 1.0).abs() > QUAT_NORM_TOL {
                return None;
            }
            for c in v.iter_mut() {
                *c /= n;
            }
        }
        evaluate(time, times, &unit, interpolation, true)?
    } else {
        evaluate(time, times, values, interpolation, false)?
    };

    if out.iter().any(|&c| !c.is_finite()) {
        return None;
    }
    if quaternion {
        let n = norm4(&out);
        if !n.is_finite() || n == 0.0 {
            return None;
        }
        for c in out.iter_mut() {
            *c /= n;
        }
    }
    Some(out)
}

fn evaluate<const N: usize>(
    time: f64,
    times: &[f64],
    values: &[[f64; N]],
    interpolation: Interpolation,
    quaternion: bool,
) -> Option<[f64; N]> {
    if time <= times[0] {
        return Some(key_value(values, 0, interpolation));
    }
    let last = times.len() - 1;
    if time >= times[last] {
        return Some(key_value(values, last, interpolation));
    }
    let seg = times.partition_point(|&key| key <= time) - 1;
    match interpolation {
        Interpolation::Step => Some(values[seg]),
        Interpolation::Linear => {
            let t = (time - times[seg]) / (times[seg + 1] - times[seg]);
            let a = values[seg];
            let b = values[seg + 1];
            Some(if quaternion {
                slerp(&a, &b, t)
            } else {
                lerp(&a, &b, t)
            })
        }
        Interpolation::CubicSpline => {
            let dt = times[seg + 1] - times[seg];
            let u = (time - times[seg]) / dt;
            let p0 = values[seg * 3 + 1];
            let m0 = scaled_tangent(values[seg * 3 + 2], dt);
            let p1 = values[(seg + 1) * 3 + 1];
            let m1 = scaled_tangent(values[(seg + 1) * 3], dt);
            Some(hermite(&p0, &m0, &p1, &m1, u))
        }
    }
}

fn key_value<const N: usize>(
    values: &[[f64; N]],
    key: usize,
    interpolation: Interpolation,
) -> [f64; N] {
    match interpolation {
        Interpolation::CubicSpline => values[key * 3 + 1],
        _ => values[key],
    }
}

fn scaled_tangent<const N: usize>(tan: [f64; N], dt: f64) -> [f64; N] {
    let mut out = [0.0f64; N];
    for i in 0..N {
        out[i] = tan[i] * dt;
    }
    out
}

fn lerp<const N: usize>(a: &[f64; N], b: &[f64; N], t: f64) -> [f64; N] {
    let mut out = [0.0f64; N];
    lerp_slice(a, b, t, &mut out);
    out
}

fn lerp_slice(a: &[f64], b: &[f64], t: f64, out: &mut [f64]) {
    for ((o, &x), &y) in out.iter_mut().zip(a).zip(b) {
        *o = x + (y - x) * t;
    }
}

fn hermite<const N: usize>(
    p0: &[f64; N],
    m0: &[f64; N],
    p1: &[f64; N],
    m1: &[f64; N],
    u: f64,
) -> [f64; N] {
    let mut out = [0.0f64; N];
    hermite_slice(p0, m0, p1, m1, u, 1.0, &mut out);
    out
}

fn hermite_slice(p0: &[f64], m0: &[f64], p1: &[f64], m1: &[f64], u: f64, dt: f64, out: &mut [f64]) {
    let u2 = u * u;
    let u3 = u2 * u;
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = (u3 - 2.0 * u2 + u) * dt;
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = (u3 - u2) * dt;
    for i in 0..out.len() {
        out[i] = h00 * p0[i] + h10 * m0[i] + h01 * p1[i] + h11 * m1[i];
    }
}

fn norm4<const N: usize>(q: &[f64; N]) -> f64 {
    let mut s = 0.0;
    for &c in q.iter() {
        s += c * c;
    }
    s.sqrt()
}

fn slerp<const N: usize>(a: &[f64; N], b: &[f64; N], t: f64) -> [f64; N] {
    let mut bb = *b;
    let mut dot = 0.0;
    for i in 0..N {
        dot += a[i] * bb[i];
    }
    if dot < 0.0 {
        for c in bb.iter_mut() {
            *c = -*c;
        }
        dot = -dot;
    }
    if dot >= 1.0 - PARALLEL_EPS {
        return lerp(a, &bb, t);
    }
    let d = dot.clamp(-1.0, 1.0);
    let theta = d.acos();
    let sin_theta = theta.sin();
    let w0 = ((1.0 - t) * theta).sin() / sin_theta;
    let w1 = (t * theta).sin() / sin_theta;
    let mut out = [0.0f64; N];
    for i in 0..N {
        out[i] = w0 * a[i] + w1 * bb[i];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: &[f64], b: &[f64]) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() < 1e-9, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn morph_weights_step_linear_multi_channel() {
        let times = [0.0, 1.0, 2.0];
        let vals = [0.1, -0.2, 0.5, 0.9, 1.5, -2.5];
        let step = sample_weights(1.5, &times, &vals, 2, Interpolation::Step).unwrap();
        approx(&step, &[0.5, 0.9]);
        let lin = sample_weights(1.5, &times, &vals, 2, Interpolation::Linear).unwrap();
        approx(&lin, &[1.0, -0.8]);
    }

    #[test]
    fn morph_weights_signed_and_extreme_kept() {
        let times = [0.0, 1.0];
        let vals = [-3.5, 12.0, 0.25, -7.0];
        let w = sample_weights(0.5, &times, &vals, 2, Interpolation::Linear).unwrap();
        approx(&w, &[-1.625, 2.5]);
    }

    #[test]
    fn morph_weights_clamps_to_endpoints() {
        let times = [1.0, 2.0];
        let vals = [0.1, 0.2, 0.3, 0.4];
        for interp in [Interpolation::Step, Interpolation::Linear] {
            let lo = sample_weights(0.0, &times, &vals, 2, interp).unwrap();
            approx(&lo, &[0.1, 0.2]);
            let hi = sample_weights(5.0, &times, &vals, 2, interp).unwrap();
            approx(&hi, &[0.3, 0.4]);
        }
        // CUBICSPLINE: in-tangents, values, out-tangents per key.
        let mut cubic = vec![0.0f64; 12];
        for (key, v) in [(0usize, [0.1, 0.2]), (1, [0.3, 0.4])] {
            cubic[(key * 3 + 1) * 2..(key * 3 + 2) * 2].copy_from_slice(&v);
        }
        let lo = sample_weights(0.0, &times, &cubic, 2, Interpolation::CubicSpline).unwrap();
        approx(&lo, &[0.1, 0.2]);
        let hi = sample_weights(5.0, &times, &cubic, 2, Interpolation::CubicSpline).unwrap();
        approx(&hi, &[0.3, 0.4]);
    }

    #[test]
    fn morph_weights_cubic_spline_layout() {
        // Per key: in-tangent, value, out-tangent, each target_count scalars.
        let times = [0.0, 2.0];
        let mut vals = Vec::new();
        for key in 0..2 {
            vals.extend([0.0, 0.0]); // in-tangents
            vals.extend([key as f64, -(key as f64)]); // values
            vals.extend([1.0, 1.0]); // out-tangents
        }
        // u=0.5, dt=2: h00=h01=0.5, h10=0.25, h11=-0.25; m0=out-tangent of
        // key 0 = [1,1], m1=in-tangent of key 1 = [0,0].
        // w0 = 0.5*0 + 0.25*1 + 0.5*1 + 0 = 0.75; w1 = 0.5*0 + 0.25*1 - 0.5*1 = -0.25.
        let w = sample_weights(1.0, &times, &vals, 2, Interpolation::CubicSpline).unwrap();
        approx(&w, &[0.75, -0.25]);
    }

    #[test]
    fn morph_weights_rejects_bad_targets_counts_and_times() {
        let times = [0.0, 1.0];
        let vals = [0.0, 0.0];
        assert!(sample_weights(0.5, &times, &vals, 0, Interpolation::Linear).is_none());
        assert!(sample_weights(
            0.5,
            &times,
            &vals,
            MAX_MORPH_TARGETS + 1,
            Interpolation::Linear
        )
        .is_none());
        assert!(sample_weights(0.5, &times, &vals, 1, Interpolation::Linear).is_some());
        assert!(sample_weights(0.5, &times, &[0.0; 4], 2, Interpolation::Linear).is_some());
        // Wrong element counts (too few / too many / cubic needing 3x).
        assert!(sample_weights(0.5, &times, &[0.0], 2, Interpolation::Linear).is_none());
        assert!(sample_weights(0.5, &times, &[0.0; 5], 2, Interpolation::Linear).is_none());
        assert!(sample_weights(0.5, &times, &[0.0; 5], 2, Interpolation::CubicSpline).is_none());
        // Cubic requires at least two keys.
        assert!(sample_weights(0.5, &[0.0], &[0.0; 3], 1, Interpolation::CubicSpline).is_none());
        // Times: empty, non-ascending, equal, negative, non-finite.
        assert!(sample_weights(0.5, &[], &[], 1, Interpolation::Linear).is_none());
        assert!(sample_weights(0.5, &[1.0, 0.0], &[0.0; 2], 1, Interpolation::Linear).is_none());
        assert!(sample_weights(0.5, &[1.0, 1.0], &[0.0; 2], 1, Interpolation::Linear).is_none());
        assert!(sample_weights(0.5, &[-1.0, 1.0], &[0.0; 2], 1, Interpolation::Linear).is_none());
        assert!(
            sample_weights(0.5, &[0.0, f64::NAN], &[0.0; 2], 1, Interpolation::Linear).is_none()
        );
        assert!(sample_weights(f64::NAN, &times, &vals, 1, Interpolation::Linear).is_none());
        // Non-finite values, including inactive keys (tangents).
        assert!(
            sample_weights(0.5, &times, &[0.0, f64::INFINITY], 1, Interpolation::Linear).is_none()
        );
        let mut cubic = [0.0; 12];
        cubic[0] = f64::NAN; // in-tangent of key 0
        assert!(sample_weights(0.5, &times, &cubic, 2, Interpolation::CubicSpline).is_none());
    }
}
