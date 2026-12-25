"""Images sent with a generation request, shared by the image and video operations.

Decoding is strict: the declared format, canonical base64, and Pillow's own
pixel bound. An edit's source and mask are fitted to the output here, so one
request means the same on every runtime (``docs/contracts/model-operations-v1.md``,
"Masks"): both are cropped alike around the centre to the output's shape and
scaled, and a mask pixel means "change" from 50% brightness.
"""

import base64
import binascii
import io
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field

# Request-body bound on one image, matching the audio input bound.
MAX_IMAGE_BASE64_CHARS = 32 * 1024 * 1024
# The mask's cut: 50% of 8-bit brightness, as the gateway checks it.
MASK_CUT = 128


class EncodedImage(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    encoding: Literal["png", "jpeg"]
    data_base64: str = Field(min_length=1, max_length=MAX_IMAGE_BASE64_CHARS)


class UnusableImage(ValueError):
    """An image the request sent cannot be used; the message is caller-safe."""


def _eight_bit(image):
    """``image``, with 16-bit grey scaled to 8 bits; Pillow's own conversion clips it to white."""
    if not image.mode.startswith("I"):
        return image
    import numpy as np
    from PIL import Image

    return Image.fromarray((np.asarray(image).astype(np.uint32) >> 8).astype(np.uint8))


def max_image_pixels() -> int | None:
    """The most pixels Pillow decodes, which also bounds what is fitted; None when it has no bound."""
    from PIL import Image

    return Image.MAX_IMAGE_PIXELS


def decode_image(image: EncodedImage, name: str = "image"):
    """Decode the request's ``name`` as the format it declares, within PIL's pixel bound."""
    try:
        data = base64.b64decode(image.data_base64, validate=True)
    except (ValueError, binascii.Error):
        raise UnusableImage(f"{name}.data_base64 is not valid base64") from None
    if base64.b64encode(data).decode("ascii") != image.data_base64:
        raise UnusableImage(f"{name}.data_base64 is not canonical base64")
    try:
        from PIL import Image, UnidentifiedImageError
    except ImportError:
        raise UnusableImage("This Torch runtime cannot decode images (Pillow is missing)") from None
    expected = "PNG" if image.encoding == "png" else "JPEG"
    try:
        decoded = Image.open(io.BytesIO(data), formats=[expected])
        width, height = decoded.size
        limit = max_image_pixels()
        if limit is not None and width * height > limit:
            raise UnusableImage(f"{name} is {width}x{height}; at most {limit} pixels are decoded")
        return _eight_bit(decoded).convert("RGB")
    except UnusableImage:
        raise
    except (UnidentifiedImageError, OSError, ValueError, Image.DecompressionBombError):
        raise UnusableImage(f"{name} is not a decodable {image.encoding.upper()} image") from None


def _kept(side: int, other: int, output: int, output_other: int) -> tuple[int, int]:
    """Where the kept part of ``side`` starts, and its length, in the output's shape."""
    length = max(1, min(side, other * output // output_other))
    return (side - length) // 2, length


def _on_canvas(pixels, canvas: tuple[int, int]):
    """``pixels`` centred on a ``canvas`` that is at least as large, its edges repeated."""
    import numpy as np

    height, width = pixels.shape[:2]
    left, top = (canvas[0] - width) // 2, (canvas[1] - height) // 2
    margins = [(top, canvas[1] - height - top), (left, canvas[0] - width - left)]
    return np.pad(pixels, margins + [(0, 0)] * (pixels.ndim - 2), mode="edge")


def fit_source(image, size: tuple[int, int], canvas: tuple[int, int]):
    """The centre of ``image`` in the shape of ``size``, scaled to it, on ``canvas``."""
    import numpy as np
    from PIL import Image

    left, width = _kept(image.width, image.height, *size)
    top, height = _kept(image.height, image.width, size[1], size[0])
    kept = image.crop((left, top, left + width, top + height))
    fitted = kept.resize(size, Image.Resampling.LANCZOS)
    return Image.fromarray(_on_canvas(np.asarray(fitted), canvas))


def fit_mask(mask, size: tuple[int, int], canvas: tuple[int, int]):
    """``mask`` fitted as :func:`fit_source` fits its image: white (255) changes, black (0) is kept.

    Each output pixel takes the mask pixel nearest to its middle, cut at
    ``MASK_CUT`` with the Rec. 601 weights the gateway's own check uses. Every
    pipeline therefore gets the same hard mask, whatever it does with grey.
    """
    import numpy as np
    from PIL import Image

    def nearest(side: int, other: int, output: int, output_other: int):
        start, length = _kept(side, other, output, output_other)
        return start + (2 * np.arange(output) + 1) * length // (2 * output)

    pixels = np.asarray(mask.convert("RGB"))
    columns = nearest(mask.width, mask.height, *size)
    rows = nearest(mask.height, mask.width, size[1], size[0])
    # The weights sum to 256, so the largest value (65280) fits 16 bits.
    pixels = pixels[np.ix_(rows, columns)].astype(np.uint16)
    brightness = (pixels[..., 0] * 77 + pixels[..., 1] * 150 + pixels[..., 2] * 29) >> 8
    marked = np.where(brightness >= MASK_CUT, 255, 0).astype(np.uint8)
    return Image.fromarray(_on_canvas(marked, canvas))
