use super::{add, dot, mix, scale, sub, unit, Camera, Canvas, Point, Projected, NEAR};

const MAX_RAY_CELLS: usize = 64;
const DEPTH_TOLERANCE: f64 = 64.0 * f64::EPSILON;

#[derive(Clone, Copy)]
pub(super) struct Ray {
    origin: Point,
    direction: Point,
}

// The normal faces the incident medium. The tangent scales by the IOR ratio.
fn refract(incident: Point, normal: Point, ratio: f64) -> Option<Point> {
    let cosine = -dot(incident, normal);
    if cosine < 0.0 {
        return None;
    }
    let tangent = scale(add(incident, scale(normal, cosine.min(1.0))), ratio);
    let squared_sine = dot(tangent, tangent);
    if !squared_sine.is_finite() || squared_sine >= 1.0 {
        return None;
    }
    unit(sub(tangent, scale(normal, (1.0 - squared_sine).sqrt())))
}

pub(super) fn through_slab(
    entry: Point,
    incident: Point,
    shade_normal: Point,
    plane_normal: Point,
    separation: f64,
    ior: f64,
) -> Result<Option<(Ray, f64)>, ()> {
    let ratio = if ior == 0.0 { 0.0 } else { 1.0 / ior };
    let entry_ray = refract(incident, shade_normal, ratio)
        .filter(|direction| dot(*direction, plane_normal) < -0.000_1);
    let internal = entry_ray
        .or_else(|| refract(incident, plane_normal, ratio))
        .ok_or(())?;
    let distance = separation / (-dot(internal, plane_normal)).max(0.000_1);
    if !distance.is_finite() || distance > 1e12 {
        return Err(());
    }
    let outgoing = if ior == 0.0 || shade_normal == plane_normal || entry_ray.is_none() {
        // Parallel interface normals restore the incident direction exactly.
        Some(incident)
    } else {
        refract(internal, plane_normal, ior)
    };
    Ok(outgoing.map(|direction| {
        (
            Ray {
                origin: add(entry, scale(internal, distance)),
                direction,
            },
            distance,
        )
    }))
}

impl Canvas {
    pub(super) fn refracted_hit(
        &mut self,
        camera: &Camera,
        ray: Ray,
        surface_depth: f64,
    ) -> Result<Option<([i32; 2], f64)>, ()> {
        let exit_depth = camera.depth(ray.origin);
        let direction_depth = dot(ray.direction, camera.forward);
        let near_depth = exit_depth.max(surface_depth).max(NEAR);
        let far_depth = self.far_opaque_depth;
        if direction_depth <= 1e-12 || near_depth > far_depth {
            return Ok(None);
        }
        let project_at_depth = |depth| {
            let distance = (depth - exit_depth) / direction_depth;
            self.project(camera, add(ray.origin, scale(ray.direction, distance)))
        };
        let start = project_at_depth(near_depth);
        let end = project_at_depth(far_depth);
        let hit = trace(
            [start, end],
            camera.perspective,
            self.pixels.dimensions(),
            &self.depth,
            &mut self.remaining_samples,
        )?;
        Ok(hit.map(|cell| (cell, near_depth * (1.0 - DEPTH_TOLERANCE))))
    }
}

fn clip_screen(start: [f64; 2], delta: [f64; 2], extent: [u32; 2]) -> Option<(f64, f64)> {
    if extent.contains(&0) {
        return None;
    }
    let mut enter: f64 = 0.0;
    let mut leave: f64 = 1.0;
    for axis in 0..2 {
        let limit = f64::from(extent[axis]);
        let [origin, change] = [start[axis], delta[axis]];
        if !origin.is_finite() || !change.is_finite() {
            return None;
        }
        if change == 0.0 {
            if !(0.0..limit).contains(&origin) {
                return None;
            }
        } else {
            let a = -origin / change;
            let b = (limit - origin) / change;
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
        }
    }
    (enter <= leave).then_some((enter, leave))
}

fn trace(
    [start, end]: [Projected; 2],
    perspective: bool,
    (width, height): (u32, u32),
    opaque_depth: &[f64],
    remaining_samples: &mut usize,
) -> Result<Option<[i32; 2]>, ()> {
    let from = [start.x, start.y];
    let to = [end.x, end.y];
    let delta = [end.x - start.x, end.y - start.y];
    let extent = [width, height];
    let Some((enter, leave)) = clip_screen(from, delta, extent) else {
        return Ok(None);
    };
    let position = mix(from, to, enter);
    let mut cell = std::array::from_fn(|axis| {
        let coordinate = if delta[axis] < 0.0 {
            position[axis].ceil() - 1.0
        } else {
            position[axis].floor()
        };
        (coordinate as i32).clamp(0, extent[axis] as i32 - 1)
    });
    let step: [i32; 2] = delta.map(|change| if change < 0.0 { -1 } else { 1 });
    let mut next: [f64; 2] = std::array::from_fn(|axis| {
        if delta[axis] == 0.0 {
            return f64::INFINITY;
        }
        let boundary = f64::from(cell[axis] + i32::from(step[axis] > 0));
        ((boundary - from[axis]) / delta[axis]).max(enter)
    });
    let stride = delta.map(|change| 1.0 / change.abs());
    let depth_at = |t: f64| {
        if perspective {
            // Depth itself is nonlinear along the projected line.
            1.0 / ((1.0 - t) / start.depth + t / end.depth)
        } else {
            (1.0 - t) * start.depth + t * end.depth
        }
    };
    let mut near = depth_at(enter);
    for _ in 0..MAX_RAY_CELLS {
        let [x, y] = cell.map(|coordinate| coordinate as u32);
        if x >= width || y >= height {
            break;
        }
        *remaining_samples = remaining_samples.checked_sub(1).ok_or(())?;
        let depth = opaque_depth[(y * width + x) as usize];
        let end_at = next[0].min(next[1]).min(leave);
        let far = depth_at(end_at);
        if depth.is_finite()
            && depth >= near * (1.0 - DEPTH_TOLERANCE)
            && depth <= far * (1.0 + DEPTH_TOLERANCE)
        {
            return Ok(Some(cell));
        }
        if end_at >= leave {
            break;
        }
        for axis in 0..2 {
            if next[axis] <= end_at {
                cell[axis] += step[axis];
                next[axis] += stride[axis];
            }
        }
        near = far;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: f64, depth: f64) -> Projected {
        Projected {
            x,
            y: 0.5,
            depth,
            inv_w: 1.0 / depth,
        }
    }

    #[test]
    fn orthographic_ray_hits_first_depth_crossing_after_exit() {
        let mut depths = [f64::INFINITY; 10];
        depths[1] = 1.0; // In front of the exit.
        depths[2] = 7.0; // Out of this ray's depth interval in the cell.
        depths[4] = 5.0;
        depths[6] = 7.0;
        let mut budget = 64;
        let result = trace(
            [point(1.25, 2.0), point(8.25, 9.0)],
            false,
            (10, 1),
            &depths,
            &mut budget,
        );
        assert_eq!(result, Ok(Some([4, 0])));
        assert_eq!(budget, 60);
    }

    #[test]
    fn perspective_ray_tests_reciprocal_depth() {
        let mut depths = [f64::INFINITY; 7];
        depths[3] = 3.2;
        let points = [point(0.5, 2.0), point(6.5, 8.0)];
        assert_eq!(
            trace(points, true, (7, 1), &depths, &mut 64),
            Ok(Some([3, 0]))
        );
        assert_eq!(trace(points, false, (7, 1), &depths, &mut 64), Ok(None));
    }

    #[test]
    fn ray_can_enter_viewport_and_counts_depth_lookups() {
        let depths = [f64::INFINITY, 4.0, f64::INFINITY, f64::INFINITY];
        let points = [point(5.5, 0.5), point(0.5, 5.5)];
        assert_eq!(
            trace(points, false, (4, 1), &depths, &mut 3),
            Ok(Some([1, 0]))
        );
        assert_eq!(trace(points, false, (4, 1), &depths, &mut 2), Err(()));
    }

    #[test]
    fn long_rays_are_bounded_even_when_no_depth_crosses() {
        let depths = [f64::INFINITY; 100];
        let mut budget = 100;
        let points = [point(0.5, 1.0), point(99.5, 100.0)];
        assert_eq!(
            trace(points, false, (100, 1), &depths, &mut budget),
            Ok(None)
        );
        assert_eq!(budget, 100 - MAX_RAY_CELLS);
    }

    #[test]
    fn slab_shifts_oblique_ray_and_restores_direction_at_parallel_exit() {
        let view = [0.6, 0.0, -0.8];
        let normal = [0.0, 0.0, 1.0];
        let (ray, distance) = through_slab([0.0; 3], view, normal, normal, 2.0, 1.5)
            .unwrap()
            .unwrap();
        assert!((distance - 2.0 / 0.84_f64.sqrt()).abs() < 1e-12);
        assert!((ray.origin[0] - 0.4 * distance).abs() < 1e-12);
        assert!((ray.origin[2] + 2.0).abs() < 1e-12);
        assert_eq!(ray.direction, view);
    }

    #[test]
    fn exit_above_critical_angle_has_no_transmitted_ray() {
        let plane = [0.0, 0.0, 1.0];
        let shade = [0.99, 0.0, (1.0_f64 - 0.99 * 0.99).sqrt()];
        let result = through_slab([0.0; 3], [0.0, 0.0, -1.0], shade, plane, 1.0, 2.0).unwrap();
        assert!(result.is_none());
    }
}
