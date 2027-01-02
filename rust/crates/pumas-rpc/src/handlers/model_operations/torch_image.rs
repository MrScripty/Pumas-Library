//! Image editing through the Torch sidecar.
//!
//! A ready image slot reports what its pipelines take, read by the sidecar
//! from their own calls and from the counterparts diffusers maps the package
//! to. A slot that reports nothing, from an older sidecar, takes text only.
//! The edit travels beside the image request, whose public body
//! (`/v1/images/generations`) carries no image.
use super::parts::{self, EncodedImage, ImagePrompt};
use super::types::*;
use pumas_app_manager::torch_client::{
    ImageEditFacts, ImageGenerationFacts, TorchEncodedImage, TorchImageEdit, TorchImageSampling,
};

fn kinds(facts: &ImageGenerationFacts) -> impl Iterator<Item = &ImageEditFacts> {
    facts.image.iter().chain(&facts.mask)
}

/// Whether the loaded model takes an image to edit.
pub(super) fn accepts_image(facts: Option<&ImageGenerationFacts>) -> bool {
    facts.is_some_and(|facts| kinds(facts).next().is_some())
}

/// The input shapes the loaded model takes. An edit model makes no image from
/// text alone.
pub(super) fn input_formats(facts: Option<&ImageGenerationFacts>) -> Vec<InputFormat> {
    let text = facts.is_none_or(|facts| facts.accepts_text);
    text.then_some(InputFormat::Text)
        .into_iter()
        .chain(accepts_image(facts).then_some(InputFormat::Prompt))
        .collect()
}

/// The roles an image part may have.
pub(super) fn image_roles(facts: Option<&ImageGenerationFacts>) -> Vec<ImageRole> {
    facts
        .and_then(|facts| facts.mask.as_ref())
        .map(|_| ImageRole::Mask)
        .into_iter()
        .collect()
}

/// The bounds an image adds to the request: its strength where the model has
/// one, and the decode limits. The strength's default is reported when every
/// kind of edit that takes a strength shares it.
pub(super) fn edit_bounds(facts: Option<&ImageGenerationFacts>) -> Vec<OptionBound> {
    let Some(facts) = facts.filter(|facts| accepts_image(Some(facts))) else {
        return Vec::new();
    };
    let mut defaults = kinds(facts)
        .filter(|kind| kind.accepts_strength)
        .map(|kind| kind.default_strength);
    let strength = defaults.next().map(|first| OptionBound {
        default: first.filter(|_| defaults.all(|default| default == first)),
        ..super::bound(OptionName::Strength, 0., 1.)
    });
    strength
        .into_iter()
        .chain(parts::source_image_bounds())
        .collect()
}

/// The steps and guidance the request states. They travel beside its body like
/// the edit does; the loaded pipeline refuses one it does not take.
pub(super) fn stated_sampling(options: &OperationOptions) -> Result<TorchImageSampling, Rejection> {
    let OperationOptions::ImageGeneration {
        steps,
        guidance,
        sampling_method,
        scheduler,
        ..
    } = options
    else {
        return Err(Rejection::invalid("image_generation options are required"));
    };
    if sampling_method.is_some() || scheduler.is_some() {
        return Err(Rejection::invalid(
            "this image pipeline offers no sampling_method or scheduler choice; omit them",
        ));
    }
    if *steps == Some(0) {
        return Err(Rejection::invalid("options.steps must be at least 1"));
    }
    if guidance.is_some_and(|value| !value.is_finite() || value < 0.) {
        return Err(Rejection::invalid(
            "options.guidance must be a finite number of at least 0",
        ));
    }
    Ok(TorchImageSampling {
        steps: *steps,
        guidance: *guidance,
    })
}

/// The image a request edits, checked before any adapter sees it; `None` for
/// a request from text alone.
pub(super) async fn edit(request: &OperationRequest) -> Result<Option<TorchImageEdit>, Rejection> {
    let OperationOptions::ImageGeneration {
        width,
        height,
        strength,
        ..
    } = &request.options
    else {
        return Err(Rejection::invalid("image_generation options are required"));
    };
    let ImagePrompt { image, mask, .. } = parts::image_prompt(&request.input)?;
    if let Some(strength) = strength {
        parts::checked_strength(*strength, image.is_some())?;
    }
    parts::check_images(image.clone(), mask.clone(), (*width, *height)).await?;
    let wire = |(encoding, data_base64): EncodedImage| TorchEncodedImage {
        encoding: match encoding {
            ImageEncoding::Png => "png",
            ImageEncoding::Jpeg => "jpeg",
        },
        data_base64,
    };
    Ok(image.map(|image| TorchImageEdit {
        image: wire(image),
        mask: mask.map(wire),
        strength: *strength,
    }))
}

/// Why the loaded model cannot run a request from text (`edit` is `None`) or
/// this edit, when it cannot.
pub(in crate::handlers) fn refusal(
    facts: Option<&ImageGenerationFacts>,
    edit: Option<&TorchImageEdit>,
) -> Option<&'static str> {
    let Some(edit) = edit else {
        return facts.is_some_and(|facts| !facts.accepts_text).then_some(
            "this model edits an image and makes none from text alone; send the image to edit as \
             an image part of a /v1/model-operations prompt",
        );
    };
    let (image, mask) = facts.map_or((None, None), |facts| (facts.image, facts.mask));
    let kind = if edit.mask.is_some() { mask } else { image };
    match kind {
        None if edit.mask.is_some() => Some(
            "this model's pipelines take no mask; send the image without one, or use a model \
             whose image_roles list mask",
        ),
        None if mask.is_some() => Some(
            "this model changes an image only where a mask marks it; add an image part with role \
             \"mask\"",
        ),
        None => Some("this model's pipelines take no input image; send text only"),
        Some(kind) if edit.strength.is_some() && !kind.accepts_strength => {
            Some(if edit.mask.is_some() {
                "this model's masked editing has no strength; omit options.strength"
            } else if mask.is_some_and(|mask| mask.accepts_strength) {
                "this model takes an image without a mask as a reference, which has no strength; \
                 send a mask or omit options.strength"
            } else {
                "this model takes the image as a reference, which has no strength; omit \
                 options.strength"
            })
        }
        Some(_) => None,
    }
}

#[cfg(test)]
#[path = "torch_image_tests.rs"]
mod tests;
