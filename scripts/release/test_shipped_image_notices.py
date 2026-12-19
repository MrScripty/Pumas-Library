"""The notices beside the desktop's third-party marks join the release notices."""

import hashlib
import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "generate_notices", Path(__file__).with_name("generate-notices.py")
)
notices = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notices)


def notice_for(name, data):
    return f"Mark\n\n  {name}  sha256 {hashlib.sha256(data).hexdigest()}\n\nLicence text\n"


class ShippedImageNoticeTests(unittest.TestCase):
    def test_each_notice_covers_the_exact_bytes_it_names(self):
        with tempfile.TemporaryDirectory() as tmp:
            public = Path(tmp)
            (public / "mark.png").write_bytes(b"png bytes")
            (public / "mark.LICENSE.txt").write_text(notice_for("mark.png", b"png bytes"))
            (public / "plain.svg").write_text("<svg/>")
            [(notice, images, text)] = notices.shipped_image_notices(public)
            self.assertEqual(notice.name, "mark.LICENSE.txt")
            self.assertEqual(images, [public / "mark.png"])
            self.assertIn("Licence text", text)

            (public / "mark.png").write_bytes(b"recoloured")
            with self.assertRaisesRegex(ValueError, "mark.png differs"):
                notices.shipped_image_notices(public)
            (public / "mark.png").unlink()
            with self.assertRaisesRegex(ValueError, "not shipped"):
                notices.shipped_image_notices(public)
            (public / "mark.LICENSE.txt").write_text("No digest here\n")
            with self.assertRaisesRegex(ValueError, "records no image digest"):
                notices.shipped_image_notices(public)

    def test_the_shipped_marks_match_their_notices(self):
        found = {
            notice.name: images
            for notice, images, _ in notices.shipped_image_notices(notices.PUBLIC)
        }
        self.assertEqual(
            [image.name for image in found["community-tokens-icon.LICENSE.txt"]],
            ["community-tokens-icon.png"],
        )
        self.assertEqual(
            [image.name for image in found["strata-icon.LICENSE.txt"]],
            ["strata-icon.svg", "strata-icon-dark.svg"],
        )


if __name__ == "__main__":
    unittest.main()
