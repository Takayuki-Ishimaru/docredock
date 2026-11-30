#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReviewPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReviewSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReviewRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReviewViewport {
    size: ReviewSize,
    fit: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReviewFocus {
    scale: f64,
    content: ReviewPoint,
    fit_mode: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReviewZoom {
    scale: f64,
    fit_mode: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReviewStrokes {
    frame_stroke: f64,
    traced_frame_stroke: f64,
    outline_stroke: f64,
}

const FRAME_SCREEN_STROKE: f64 = 1.5;
const OUTLINE_SCREEN_STROKE: f64 = 3.5;

// Match System.Math.Min/Max on NaN and signed zero.
fn min(left: f64, right: f64) -> f64 {
    if left < right || left.is_nan() || (left == right && left.is_sign_negative()) {
        left
    } else {
        right
    }
}

fn max(left: f64, right: f64) -> f64 {
    if right < left || left.is_nan() || (left == right && right.is_sign_negative()) {
        left
    } else {
        right
    }
}

fn clamp(value: f64, lower: f64, upper: f64) -> f64 {
    if value < lower {
        lower
    } else if value > upper {
        upper
    } else {
        value
    }
}

#[no_mangle]
pub extern "C" fn dr_review_viewport(
    pane: ReviewSize,
    window: ReviewSize,
    image: ReviewSize,
    has_image: u32,
) -> ReviewViewport {
    // If the pane hasn't been measured, estimate it from the window.
    let size = if pane.width > 1.0 && pane.height > 1.0 {
        pane
    } else {
        ReviewSize {
            width: max(1.0, window.width * 0.55),
            height: max(1.0, window.height * 0.7),
        }
    };
    let fit = if has_image == 0 {
        1.0
    } else {
        max(
            0.01,
            min(
                (size.width - 2.0) / image.width,
                (size.height - 2.0) / image.height,
            ),
        )
    };
    ReviewViewport { size, fit }
}

fn frame_for_focus(target: ReviewRect, image: ReviewSize) -> ReviewRect {
    let margin = max(24.0, max(target.width, target.height) * 0.5);
    let frame = ReviewRect {
        x: target.x - margin,
        y: target.y - margin,
        width: target.width + margin + margin,
        height: target.height + margin + margin,
    };

    // Avalonia intersects by starting at this rectangle's bounds and replacing
    // a bound only when the other rectangle moves it inward.
    let left = if 0.0 > frame.x { 0.0 } else { frame.x };
    let top = if 0.0 > frame.y { 0.0 } else { frame.y };
    let right = frame.x + frame.width;
    let bottom = frame.y + frame.height;
    let image_right = 0.0 + image.width;
    let image_bottom = 0.0 + image.height;
    let clipped_right = if image_right < right {
        image_right
    } else {
        right
    };
    let clipped_bottom = if image_bottom < bottom {
        image_bottom
    } else {
        bottom
    };
    if clipped_right > left && clipped_bottom > top {
        ReviewRect {
            x: left,
            y: top,
            width: clipped_right - left,
            height: clipped_bottom - top,
        }
    } else {
        frame
    }
}

#[no_mangle]
pub extern "C" fn dr_review_focus_zoom(
    target: ReviewRect,
    image: ReviewSize,
    viewport: ReviewViewport,
) -> ReviewFocus {
    let frame = frame_for_focus(target, image);
    let scale = min(
        viewport.size.width / frame.width,
        viewport.size.height / frame.height,
    );
    let fit_mode = scale <= viewport.fit * 1.05;
    ReviewFocus {
        scale: if fit_mode { viewport.fit } else { scale },
        content: ReviewPoint {
            x: frame.x + frame.width / 2.0,
            y: frame.y + frame.height / 2.0,
        },
        fit_mode: u32::from(fit_mode),
    }
}

#[no_mangle]
pub extern "C" fn dr_review_content_point(
    anchor: ReviewPoint,
    origin: ReviewPoint,
    scale: f64,
) -> ReviewPoint {
    ReviewPoint {
        x: (anchor.x - origin.x) / scale,
        y: (anchor.y - origin.y) / scale,
    }
}

#[no_mangle]
pub extern "C" fn dr_review_zoom_state(
    requested: f64,
    fit: f64,
    maximum: f64,
    was_fit: u32,
) -> ReviewZoom {
    let minimum = min(fit, 1.0);
    let scale = clamp(requested, minimum, max(maximum, minimum));
    ReviewZoom {
        scale,
        fit_mode: u32::from(was_fit != 0 || (scale - fit).abs() < 1e-9),
    }
}

#[no_mangle]
pub extern "C" fn dr_review_strokes(scale: f64) -> ReviewStrokes {
    ReviewStrokes {
        frame_stroke: FRAME_SCREEN_STROKE / scale,
        traced_frame_stroke: (FRAME_SCREEN_STROKE * 0.6) / scale,
        outline_stroke: OUTLINE_SCREEN_STROKE / scale,
    }
}

#[no_mangle]
pub extern "C" fn dr_review_scroll_offset(
    content: ReviewPoint,
    anchor: ReviewPoint,
    extent: ReviewSize,
    viewport: ReviewSize,
    scale: f64,
) -> ReviewPoint {
    ReviewPoint {
        x: clamp(
            content.x * scale - anchor.x,
            0.0,
            max(0.0, extent.width - viewport.width),
        ),
        y: clamp(
            content.y * scale - anchor.y,
            0.0,
            max(0.0, extent.height - viewport.height),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn point(x: f64, y: f64) -> ReviewPoint {
        ReviewPoint { x, y }
    }

    const fn size(width: f64, height: f64) -> ReviewSize {
        ReviewSize { width, height }
    }

    const fn rect(x: f64, y: f64, width: f64, height: f64) -> ReviewRect {
        ReviewRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn measured_viewport_fits_with_two_pixel_clearance() {
        let viewport =
            dr_review_viewport(size(400.0, 300.0), size(0.0, 0.0), size(800.0, 600.0), 1);
        assert_eq!(viewport.size.width, 400.0);
        assert_eq!(viewport.size.height, 300.0);
        assert_eq!(viewport.fit, 298.0 / 600.0);
    }

    #[test]
    fn unmeasured_and_absent_images_preserve_fallbacks() {
        let hidden = size(300.0, 1.0);
        let window = size(0.0, 100.0);
        let image = size(800.0, 600.0);
        let viewport = dr_review_viewport(hidden, window, image, 1);
        assert_eq!(viewport.size.width, 1.0);
        assert_eq!(viewport.size.height, 70.0);
        assert_eq!(viewport.fit, 0.01);
        assert_eq!(dr_review_viewport(hidden, window, image, 0).fit, 1.0);
    }

    #[test]
    fn focus_clips_a_small_target_at_the_image_edge() {
        let image = size(800.0, 600.0);
        let viewport = dr_review_viewport(size(400.0, 300.0), size(0.0, 0.0), image, 1);
        let focus = dr_review_focus_zoom(rect(0.0, 0.0, 1.0, 1.0), image, viewport);
        assert_eq!(focus.fit_mode, 0);
        assert_eq!(focus.scale, 12.0);
        assert_eq!(focus.content, point(12.5, 12.5));
    }

    #[test]
    fn non_overlapping_focus_keeps_inflated_original() {
        let image = size(800.0, 600.0);
        let viewport = dr_review_viewport(size(400.0, 300.0), size(0.0, 0.0), image, 1);
        // This frame's left edge touches, but does not extend onto, the image.
        let focus = dr_review_focus_zoom(rect(824.0, 1200.0, 30.0, 40.0), image, viewport);
        assert_eq!(focus.fit_mode, 0);
        assert_eq!(focus.scale, 300.0 / 88.0);
        assert_eq!(focus.content, point(839.0, 1220.0));
    }

    #[test]
    fn nearly_full_page_focus_uses_whole_page_fit() {
        let image = size(1200.0, 800.0);
        let viewport = dr_review_viewport(size(400.0, 200.0), size(0.0, 0.0), image, 1);
        let focus =
            dr_review_focus_zoom(rect(0.0, 0.0, image.width, image.height), image, viewport);
        assert_eq!(focus.fit_mode, 1);
        assert_eq!(focus.scale, viewport.fit);
    }

    #[test]
    fn zoom_clamps_and_projects_stroke_widths() {
        let fitted = dr_review_zoom_state(0.1, 0.5, 8.0, 0);
        assert_eq!(fitted.scale, 0.5);
        assert_eq!(fitted.fit_mode, 1);
        let bounded = dr_review_zoom_state(20.0, 0.5, 8.0, 0);
        assert_eq!(bounded.scale, 8.0);
        assert_eq!(bounded.fit_mode, 0);
        let strokes = dr_review_strokes(bounded.scale);
        assert_eq!(strokes.frame_stroke * bounded.scale, 1.5);
        assert_eq!(strokes.traced_frame_stroke * bounded.scale, 1.5 * 0.6);
        assert_eq!(strokes.outline_stroke * bounded.scale, 3.5);
        assert_eq!(dr_review_zoom_state(0.1, 3.0, 8.0, 0).scale, 1.0);
        assert_eq!(dr_review_zoom_state(2.0, 0.5, 8.0, 1).fit_mode, 1);
    }

    #[test]
    fn anchors_preserve_image_point_until_extent_limit() {
        let anchor = point(20.0, 50.0);
        let content = dr_review_content_point(anchor, point(-100.0, -10.0), 2.0);
        assert_eq!(content, point(60.0, 30.0));
        let offset =
            dr_review_scroll_offset(content, anchor, size(300.0, 200.0), size(100.0, 100.0), 3.0);
        assert_eq!(offset, point(160.0, 40.0));
        let offset =
            dr_review_scroll_offset(content, anchor, size(150.0, 80.0), size(100.0, 100.0), 3.0);
        assert_eq!(offset, point(50.0, 0.0));
    }

    #[test]
    fn math_preserves_dotnet_nan_and_signed_zero_behavior() {
        assert!(min(1.0, f64::NAN).is_nan());
        assert!(max(f64::NAN, 1.0).is_nan());
        assert!(min(0.0, -0.0).is_sign_negative());
        assert!(max(-0.0, 0.0).is_sign_positive());
        let viewport = dr_review_viewport(
            size(0.0, 0.0),
            size(f64::NAN, f64::NAN),
            size(800.0, 600.0),
            1,
        );
        assert!(viewport.fit.is_nan());
        assert_eq!(dr_review_zoom_state(0.5, viewport.fit, 8.0, 0).scale, 0.5);
        assert!(dr_review_scroll_offset(
            point(f64::NAN, 0.0),
            point(0.0, 0.0),
            size(80.0, 80.0),
            size(100.0, 100.0),
            1.0,
        )
        .x
        .is_nan());
    }
}
