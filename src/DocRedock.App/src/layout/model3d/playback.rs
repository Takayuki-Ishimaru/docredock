use std::{cell::Cell, fmt::Write};

use image::RgbaImage;

use super::{assets, gltf, raster, BoxError, Frame, PosterFrame, Scene};
use crate::cancellation;

const MAX_MODELS: usize = 4;
const MAX_FRAMES: usize = 64;
const TARGET_FPS: f64 = 16.0;
const MAX_EDGE: f64 = 256.0;
const MAX_TRIANGLE_FRAMES: usize = 300_000;
const MAX_PIXEL_SAMPLES: usize = 16_000_000;
const MAX_FRAGMENT: usize = 2 * 1024 * 1024;

thread_local! {
    static REMAINING: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn with_model_playback<T>(render: impl FnOnce() -> T) -> T {
    struct Reset(usize);

    impl Drop for Reset {
        fn drop(&mut self) {
            REMAINING.set(self.0);
        }
    }

    let _reset = Reset(REMAINING.replace(MAX_MODELS));
    render()
}

pub(super) fn enabled() -> bool {
    REMAINING.get() > 0
}

pub(super) fn append(
    output: &mut String,
    source: &gltf::Source<'_>,
    scene: &Scene,
    frame: Frame,
    clip: usize,
    poster: &RgbaImage,
    mut model: gltf::Model,
) -> Result<bool, BoxError> {
    let Some(seconds) = source
        .duration(clip)
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.10)
    else {
        return Ok(false);
    };
    // The render budget limits the sampling rate without shortening the clip.
    let frames = (seconds * TARGET_FPS).ceil().clamp(2.0, MAX_FRAMES as f64) as usize;
    if model.triangles.len().saturating_mul(frames) > MAX_TRIANGLE_FRAMES || !enabled() {
        return Ok(false);
    }
    REMAINING.set(REMAINING.get() - 1);

    let [width, height] = scene.size;
    let reduction = (MAX_EDGE / width.max(height)).min(1.0);
    let mut preview = scene.clone();
    preview.size = [width * reduction, height * reduction];
    preview.camera.focal *= reduction;
    let duration_ms = seconds * 1000.0;
    let interval = 1.0 / frames as f64;
    let mut svg = String::from(concat!(
        r#"<g data-docredock-kind="model3d-playback">"#,
        r#"<style>@media (prefers-reduced-motion: reduce){.dr-3d-live{display:none}.dr-3d-poster{visibility:visible!important}}</style>"#,
        r#"<g class="dr-3d-poster"><set attributeName="visibility" to="hidden" begin="0s" dur="indefinite"/>"#,
    ));
    if !assets::write_rgba(&mut svg, poster, frame, "model3d")? {
        return Ok(false);
    }
    svg.push_str(r#"</g><g class="dr-3d-live">"#);
    let mut remaining_samples = MAX_PIXEL_SAMPLES;
    for index in 0..frames {
        cancellation::checkpoint()?;
        let progress = index as f64 * interval;
        let Some(sampled) = source.model(
            scene.transform,
            Some(PosterFrame { clip, progress }),
            Some(model),
        ) else {
            return Ok(false);
        };
        model = sampled;
        let Some(pixels) = raster::draw_with_budget(&preview, &model, &mut remaining_samples)?
        else {
            return Ok(false);
        };
        write!(
            svg,
            concat!(
                r#"<g visibility="hidden"><animate attributeName="visibility" calcMode="discrete" "#,
                r#"values="visible;hidden;hidden" keyTimes="0;{:.9};1" "#,
                r#"begin="{:.6}ms" dur="{:.6}ms" repeatCount="indefinite"/>"#,
            ),
            interval,
            progress * duration_ms,
            duration_ms,
        )?;
        if !assets::write_rgba(&mut svg, &pixels, frame, "model3d-frame")? {
            return Ok(false);
        }
        svg.push_str("</g>");
        if svg.len() > MAX_FRAGMENT {
            return Ok(false);
        }
    }
    svg.push_str("</g></g>");
    if output.len().saturating_add(svg.len()) > super::super::MAX_SVG_BYTES {
        return Ok(false);
    }
    output.push_str(&svg);
    Ok(true)
}
