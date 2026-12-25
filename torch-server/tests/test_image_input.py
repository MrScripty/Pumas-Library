"""Images sent with a request: strict decoding, and one meaning for a mask."""

import base64
import io
import sys
import unittest
from pathlib import Path

import numpy as np
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from image_input import (  # noqa: E402
    EncodedImage,
    UnusableImage,
    decode_image,
    fit_mask,
    fit_source,
)


def encoded(image, fmt="PNG"):
    output = io.BytesIO()
    image.save(output, format=fmt)
    return base64.b64encode(output.getvalue()).decode("ascii")


def png(image):
    return EncodedImage(encoding="png", data_base64=encoded(image))


class DecodingTests(unittest.TestCase):
    def test_declared_format_decodes_to_rgb(self):
        image = decode_image(png(Image.new("RGBA", (8, 4))))
        self.assertEqual((image.mode, image.size), ("RGB", (8, 4)))

    def test_mismatched_or_noncanonical_data_is_refused_by_the_input_it_names(self):
        for image in (
            EncodedImage(encoding="jpeg", data_base64=encoded(Image.new("RGB", (8, 4)))),
            EncodedImage(encoding="png", data_base64="not base64!"),
        ):
            with self.subTest(image.encoding), self.assertRaisesRegex(UnusableImage, "^mask"):
                decode_image(image, "mask")

    def test_sixteen_bit_grey_keeps_its_brightness(self):
        # Pillow's own conversion clips it, which would turn dark grey white.
        dark = Image.fromarray(np.full((4, 4), 0x2000, dtype=np.uint16))
        self.assertEqual(decode_image(png(dark)).getpixel((0, 0)), (32, 32, 32))


class FittingTests(unittest.TestCase):
    def test_white_changes_and_grey_is_cut_at_half_brightness(self):
        levels = np.array([[0, 127, 128, 255]], dtype=np.uint8)
        mask = Image.fromarray(levels).convert("RGB")
        fitted = np.asarray(fit_mask(mask, (4, 1), (4, 1)))
        self.assertEqual(fitted.tolist(), [[0, 0, 255, 255]])
        # Brightness, not any one channel: pure green is bright, pure red is not.
        colours = Image.fromarray(np.array([[[255, 0, 0], [0, 255, 0]]], dtype=np.uint8))
        self.assertEqual(np.asarray(fit_mask(colours, (2, 1), (2, 1))).tolist(), [[0, 255]])

    def test_a_mask_and_its_source_are_cropped_and_padded_alike(self):
        for size, output, canvas in (
            ((200, 100), (50, 50), (64, 64)),
            ((100, 200), (50, 50), (64, 64)),
            ((96, 64), (150, 100), (160, 112)),
        ):
            with self.subTest(size=size, output=output):
                pixels = np.zeros((size[1], size[0], 3), dtype=np.uint8)
                pixels[size[1] // 4 : size[1] // 2, size[0] // 2 :] = 255
                image = Image.fromarray(pixels)
                source = np.asarray(fit_source(image, output, canvas).convert("L")) >= 128
                mask = np.asarray(fit_mask(image, output, canvas)) >= 128
                self.assertEqual(source.shape, (canvas[1], canvas[0]))
                self.assertTrue(mask.any())
                # Only the resampled rim may differ.
                self.assertLess((source != mask).mean(), 0.03)

    def test_the_mask_reads_the_pixels_the_gateway_checked(self):
        # handlers/model_operations/parts.rs, kept_pixels: 10 of 30 columns are
        # kept from column 10, and output pixel x reads 10 + (2x+1)*10/(2*4).
        columns = [11, 13, 16, 18]
        for marked in range(30):
            pixels = np.zeros((10, 30, 3), dtype=np.uint8)
            pixels[:, marked] = 255
            fitted = np.asarray(fit_mask(Image.fromarray(pixels), (4, 4), (4, 4)))
            with self.subTest(marked):
                self.assertEqual(
                    [bool(value) for value in fitted[0]], [c == marked for c in columns]
                )


if __name__ == "__main__":
    unittest.main()
