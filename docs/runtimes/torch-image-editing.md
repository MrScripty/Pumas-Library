# Image editing with Torch

Diffusers packages served by the Torch runtime can edit an image as well as
make one from text, when Diffusers has a pipeline for it. Pumas finds this out
when the model loads, so nothing has to be configured. The model's capability
descriptor shows the result: `prompt` in `input_formats` means it takes an
image, `"image_roles": ["mask"]` that it takes a mask.

In **Try it**, choose the image to edit, then paint over what should change or
load a mask file of the same size. Through the API, send the image and its mask
as described in the [contract](../contracts/model-operations-v1.md#masks). White
changes, black is kept.

## Which models can do what

Pumas has no list of models. It reads the loaded pipeline's own parameters and
Diffusers' mapping between pipelines
([rules](../contracts/torch-provider-protocol.md#image-edits)). With Diffusers
0.43.0, the version in the Torch 2.15.0 runtime, its sources give:

| Package's pipeline | From text | Image | Image and mask |
| --- | --- | --- | --- |
| `ZImagePipeline`, `QwenImagePipeline`, `FluxPipeline`, `StableDiffusionPipeline`, `StableDiffusionXLPipeline`, `StableDiffusion3Pipeline` | yes | yes | yes |
| `Flux2Pipeline`, `Flux2KleinPipeline`, `FluxKontextPipeline`, `GlmImagePipeline` | yes | yes, as a reference | no |
| `QwenImageEditPipeline` | no | yes, as a reference | yes |
| `QwenImageEditPlusPipeline` | no | yes, as a reference | no |
| `FluxFillPipeline` and other inpainting pipelines | no | no | yes |
| ControlNet pipelines | as before | no | no |

An image taken *as a reference* is seen whole and has no `strength`.

An edit runs a second pipeline over the weights that are already loaded. It
needs no second copy of them, and generation from text is unchanged.

The model works on a grid of cells, usually 8 pixels wide. A white line thinner
than that can fall between them; a mask that marks no cell at all is refused.

## Choosing a strength

`strength` sets how far the masked part may move from the source, or the whole
picture without a mask. Raise it towards 1 when the old look shows through.
Left out, the pipeline's own default applies.

`strength` also shortens the run: a pipeline does about `steps` x `strength`
steps. A distilled model with few steps can be left with none at a low
strength, and Pumas then refuses the request and says so. Steps and guidance
come from the model's [inference settings](inference-settings.md).

## What stays the same

Outside the mask the picture keeps its content, not its exact pixels: the
pipeline decodes the whole image again. Pumas does not paste the original back.
