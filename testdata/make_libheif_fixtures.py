"""Regenerate the libheif-muxed fixtures and their reference pixels.

    python -m venv venv && venv/bin/pip install pillow-heif
    venv/bin/python testdata/make_libheif_fixtures.py

Writes, next to this script:

- libheif_grid.heic: a smooth 8-bit test pattern, 200x136, stored as a grid
  of 64x64 tiles (so the canvas is cropped), rotated for display by EXIF
  orientation 6 (which libheif writes as irot), with a 48-pixel thumbnail.
- libheif_10bit_alpha.heic: a 10-bit 96x64 pattern with an alpha gradient,
  stored as a single picture.
- libheif_1024.heic: a 1024x1024 8-bit pattern as one picture, large enough
  that heif-oxide decodes it on several threads. No reference file.
- libheif_*.ref: libheif's own decode of each file, every 4th pixel of
  every 4th row, 8-bit RGB (or 16-bit big-endian RGBA for the 10-bit file),
  preceded by a little header: width and height as u16 big-endian.

The pattern is smooth so that decoders that upsample chroma differently
still agree to within a few code values: the Rust tests compare against
these references with a small tolerance.
"""

import struct
from pathlib import Path

import pillow_heif
from PIL import Image

HERE = Path(__file__).resolve().parent
STEP = 4


def pattern(width, height, maximum):
    """R rises left to right, G top to bottom, B falls along the diagonal."""
    pixels = []
    for y in range(height):
        for x in range(width):
            r = x / (width - 1)
            g = y / (height - 1)
            b = 1.0 - (r + g) / 2
            pixels.append(tuple(round(c * maximum) for c in (r, g, b)))
    return pixels


def write_reference(path, width, height, rows, fmt):
    data = struct.pack(">HH", width, height)
    for y in range(0, height, STEP):
        for x in range(0, width, STEP):
            data += struct.pack(fmt, *rows[y * width + x])
    path.write_bytes(data)


def grid_fixture():
    width, height = 200, 136
    image = Image.new("RGB", (width, height))
    image.putdata(pattern(width, height, 255))
    exif = Image.Exif()
    exif[0x0112] = 6  # Orientation: rotate 90° clockwise for display
    path = HERE / "libheif_grid.heic"
    heif = pillow_heif.from_pillow(image)
    heif.save(path, quality=90, tile_size=64, thumbnails=[48], exif=exif.tobytes())

    decoded = pillow_heif.open_heif(path, convert_hdr_to_8bit=True)
    width, height = decoded.size
    assert (width, height) == (136, 200), decoded.size
    rgb = Image.frombytes(decoded.mode, decoded.size, bytes(decoded.data), "raw",
                          decoded.mode, decoded.stride).convert("RGB")
    assert rgb.getpixel((width - 1, 0))[0] < 20, "expected the rotated pattern"
    write_reference(HERE / "libheif_grid.ref", width, height, list(rgb.get_flattened_data()), ">BBB")


def ten_bit_alpha_fixture():
    width, height = 96, 64
    colours = pattern(width, height, 1023)
    alpha = [round(x / (width - 1) * 1023) for _ in range(height) for x in range(width)]
    raw = b"".join(
        struct.pack("<HHHH", *(c << 6 for c in rgb), a << 6) for rgb, a in zip(colours, alpha)
    )
    heif = pillow_heif.from_bytes(mode="RGBA;16", size=(width, height), data=raw)
    path = HERE / "libheif_10bit_alpha.heic"
    heif.save(path, quality=90)

    decoded = pillow_heif.open_heif(path, convert_hdr_to_8bit=False)
    assert decoded.size == (width, height), decoded.size
    # pillow-heif widens the 10-bit samples to 16 bits.
    assert decoded.mode == "RGBA;16", decoded.mode
    assert decoded.stride == width * 8, "unexpected row stride"
    samples = struct.unpack(f"<{width * height * 4}H", bytes(decoded.data)[: width * height * 8])
    rows = [samples[i:i + 4] for i in range(0, len(samples), 4)]
    write_reference(HERE / "libheif_10bit_alpha.ref", width, height, rows, ">HHHH")


def large_fixture():
    size = 1024
    image = Image.new("RGB", (size, size))
    image.putdata(pattern(size, size, 255))
    pillow_heif.from_pillow(image).save(HERE / "libheif_1024.heic", quality=50)


if __name__ == "__main__":
    print("libheif", pillow_heif.libheif_version())
    grid_fixture()
    ten_bit_alpha_fixture()
    large_fixture()
