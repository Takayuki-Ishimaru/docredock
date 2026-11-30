use serde::Deserialize;

use super::{
    super::{
        animation_sampling::{self, Interpolation},
        Point, PosterFrame,
    },
    Document, RangeUse,
};

const MAX_CHANNELS: usize = 12_288;
const MAX_KEY_VALUES: usize = 1_000_000;

#[derive(Deserialize)]
struct Animation {
    channels: Vec<Channel>,
    samplers: Vec<Sampler>,
    extensions: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Channel {
    sampler: usize,
    target: Target,
    extensions: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Target {
    node: usize,
    path: String,
    extensions: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Sampler {
    input: usize,
    output: usize,
    interpolation: Option<String>,
    extensions: Option<serde_json::Value>,
}

#[derive(Clone, Default)]
pub(super) struct Pose {
    pub translation: Option<Point>,
    pub rotation: Option<[f64; 4]>,
    pub scale: Option<Point>,
    pub weights: Option<Vec<f64>>,
}

fn clip(document: &Document, index: usize) -> Option<Animation> {
    let animation: Animation =
        serde_json::from_value(document.animations.get(index)?.clone()).ok()?;
    (!animation.channels.is_empty()
        && animation.channels.len() <= MAX_CHANNELS
        && animation.extensions.is_none())
    .then_some(animation)
}

fn duration(document: &Document, data: &[u8], animation: &Animation) -> Option<f64> {
    let mut duration: f64 = 0.0;
    for channel in &animation.channels {
        let sampler = animation.samplers.get(channel.sampler)?;
        let input = document.float_range(data, sampler.input, "SCALAR")?;
        let end = input.f64(input.count - 1, 0);
        if !end.is_finite() || end < 0.0 {
            return None;
        }
        duration = duration.max(end);
    }
    Some(duration)
}

pub(super) fn clip_duration(document: &Document, data: &[u8], index: usize) -> Option<f64> {
    duration(document, data, &clip(document, index)?)
}

pub(super) fn sample(
    document: &Document,
    data: &[u8],
    poster: Option<PosterFrame>,
) -> Option<Vec<Pose>> {
    let mut poses = vec![Pose::default(); document.nodes.len()];
    let Some(frame) = poster else {
        return Some(poses);
    };
    // An unselected clip may use channels irrelevant to a static preview.
    let animation = clip(document, frame.clip)?;
    let time = frame.progress * duration(document, data, &animation)?;
    let mut samples = 0;
    for channel in &animation.channels {
        let sampler = animation.samplers.get(channel.sampler)?;
        let target = &channel.target;
        let node = document.nodes.get(target.node)?;
        if channel.extensions.is_some()
            || target.extensions.is_some()
            || sampler.extensions.is_some()
            || node.matrix.is_some()
        {
            return None;
        }
        let pose = poses.get_mut(target.node)?;
        let input = document.float_range(data, sampler.input, "SCALAR")?;
        let interpolation = match sampler.interpolation.as_deref() {
            None | Some("LINEAR") => Interpolation::Linear,
            Some("STEP") => Interpolation::Step,
            Some("CUBICSPLINE") => Interpolation::CubicSpline,
            _ => return None,
        };
        let (output, components) = match target.path.as_str() {
            "weights" => {
                let count = document.meshes.get(node.mesh?)?.target_count()?;
                if count == 0 {
                    return None;
                }
                let output =
                    document.range(data, sampler.output, &["SCALAR"], RangeUse::Attribute)?;
                if !output.normalized_attribute() {
                    return None;
                }
                (output, count)
            }
            "rotation" => (document.float_range(data, sampler.output, "VEC4")?, 1),
            "translation" | "scale" => (document.float_range(data, sampler.output, "VEC3")?, 1),
            _ => return None,
        };
        let factor = if interpolation == Interpolation::CubicSpline {
            3
        } else {
            1
        };
        if input.count.checked_mul(factor)?.checked_mul(components)? != output.count {
            return None;
        }
        samples += output.count;
        if samples > MAX_KEY_VALUES {
            return None;
        }
        let keys: Vec<_> = (0..input.count).map(|i| input.f64(i, 0)).collect();
        match target.path.as_str() {
            "weights" if pose.weights.is_none() => {
                let weights: Vec<_> = (0..output.count).map(|i| output.f64(i, 0)).collect();
                pose.weights = Some(animation_sampling::sample_weights(
                    time,
                    &keys,
                    &weights,
                    components,
                    interpolation,
                )?);
            }
            "rotation" if pose.rotation.is_none() => {
                pose.rotation = Some(animation_sampling::sample(
                    time,
                    &keys,
                    &output.vectors(),
                    interpolation,
                    true,
                )?);
            }
            "translation" | "scale" => {
                let slot = if target.path == "scale" {
                    &mut pose.scale
                } else {
                    &mut pose.translation
                };
                if slot.is_some() {
                    return None;
                }
                *slot = Some(animation_sampling::sample(
                    time,
                    &keys,
                    &output.vectors(),
                    interpolation,
                    false,
                )?);
            }
            _ => return None,
        }
    }
    Some(poses)
}
