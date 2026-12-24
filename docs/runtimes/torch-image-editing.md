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

Measured with `cc-nms/tiny-sd-turbo`, a very small Stable Diffusion model, on
Torch 2.15.0 with Diffusers 0.43.0: a photo of a cottage at 512x512, the prompt
"a stone cottage with a bright red front door", 8 steps, guidance 1 and the
same seed. The mask covers the door, about 5% of the picture. The numbers are
the mean difference from the source per channel, out of 255; the colour shift
is the signed mean over red, green and blue.

| Edit | In the mask | Outside it | Outside, PSNR | Outside, colour shift |
| --- | --- | --- | --- | --- |
| No mask | 51.4 | 47.0 | 12.1 dB | -2.9, +11.1, +9.4 |
| Mask, `strength` left out (1.0) | 55.5 | 19.5 | 19.3 dB | +1.4, +1.1, +1.2 |
| Mask, `strength` 0.9 | 41.9 | 19.5 | 19.3 dB | +1.3, +1.2, +1.2 |
| Mask, `strength` 0.6 | 14.7 | 19.5 | 19.3 dB | +1.5, +1.2, +0.9 |
| Mask, `strength` 0.3 | 12.5 | 19.5 | 19.3 dB | +1.5, +1.2, +1.0 |

The door turned red only with the strength left out; at 0.9 it was grey, and at
0.6 and below it stayed blue. Outside the mask the difference is the same at
every strength, so it comes from decoding, and the colour does not drift as the
strength rises. It is large here because this package has a miniature decoder,
which redraws fine texture such as stones and grass. A text request gave the
same bytes before and after the edits.
