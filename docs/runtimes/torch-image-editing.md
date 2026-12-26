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

What the mask keeps stays exactly as it was, pixel for pixel, when the output
has the source's own size or only crops it. The pipeline decodes the whole
image again, so Pumas puts the source's pixels back after it. The new picture
starts inside the marked area, over three pixels, so mark a little more than
you want changed. An output of another size holds a scaled copy of the source
there, and the answer says so
([contract](../contracts/model-operations-v1.md#masks)). Some Diffusers
pipelines can paste the source back themselves, but only when asked to crop
around the mask, which Pumas does not do.

Measured on Torch 2.15.0 with Diffusers 0.43.0: a photo of a cottage, the prompt
"a stone cottage with a bright red front door" and the same seed. The mask
covers the door, about 5% of the picture. The numbers are the mean difference
from the source per channel, out of 255. "From the pipeline" is the picture
before Pumas puts the source back:

| Model and output | In the mask | Outside, from the pipeline | Outside, in the answer |
| --- | --- | --- | --- |
| `Tongyi-MAI/Z-Image-Turbo`, 1024x1024, 9 steps | 76.6 | 9.1 | 0 |
| `cc-nms/tiny-sd-turbo`, 512x512, 8 steps | 53.7 | 19.5 | 0 |

The difference before is large for `tiny-sd-turbo` because this package has a
miniature decoder, which redraws fine texture such as stones and grass.

Around the door no line shows at the mask's edge. That depends on what the model
paints: asked for a cloud in the plain grey sky, Z-Image-Turbo painted the
marked area bluer than the sky around it, and the shape of the mask shows. A
mask that ends at an edge in the picture, or a lower `strength`, avoids that.

`strength` decides whether the edit shows at all. With `tiny-sd-turbo` the door
turned red only with the strength left out (1.0); at 0.9 it was grey, and at 0.6
and below it stayed blue. A text request gave the same bytes before and after
the edits.
