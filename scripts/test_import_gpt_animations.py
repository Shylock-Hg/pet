import io
import struct
import unittest

from PIL import Image

from import_gpt_animations import MAGIC, SIZE, make_pack


class ImportAnimationTest(unittest.TestCase):
    def test_reads_frames_in_row_major_order(self):
        columns, rows = 2, 3
        frame_width, frame_height = 640, 360
        colors = [
            (255, 0, 0),
            (0, 255, 0),
            (0, 0, 255),
            (255, 255, 0),
            (0, 255, 255),
            (255, 0, 255),
        ]
        sheet = Image.new("RGB", (columns * frame_width, rows * frame_height))
        for index, color in enumerate(colors):
            x = (index % columns) * frame_width
            y = (index // columns) * frame_height
            sheet.paste(color, (x, y, x + frame_width, y + frame_height))
        source = io.BytesIO()
        sheet.save(source, "WEBP", lossless=True)

        pack = make_pack(source.getvalue(), 12, len(colors), columns, rows)

        self.assertEqual(
            struct.unpack_from("<8sHHHH", pack), (MAGIC, 12, len(colors), *SIZE)
        )
        payload_start = 16 + len(colors) * 8
        for index, color in enumerate(colors):
            with self.subTest(frame=index):
                offset, length = struct.unpack_from("<II", pack, 16 + index * 8)
                start = payload_start + offset
                with Image.open(io.BytesIO(pack[start : start + length])) as frame:
                    pixel = frame.convert("RGBA").getpixel((SIZE[0] // 2, SIZE[1] // 2))
                for actual, expected in zip(pixel, (*color, 255)):
                    self.assertAlmostEqual(actual, expected, delta=5)
