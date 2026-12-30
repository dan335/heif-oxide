# heif-oxide

Pure-Rust HEIF/HEIC still-image decoder. No C dependencies, no `unsafe` in
this crate, MIT OR Apache-2.0. Requires Rust 1.88 or newer.

Parses the HEIF container (ISO/IEC 23008-12) and decodes the HEVC payload
with [`rust_h265`](https://crates.io/crates/rust_h265) 0.5 — a pure-Rust
HEVC decoder (its only `unsafe` is one documented module that supports its
multithreaded decoding). To our knowledge this is the first
permissively-licensed way to open iPhone photos in Rust without linking
libheif/libde265.

```rust
let image = heif_oxide::decode_file("photo.heic")?;
println!("{}x{}, {} channels, {}-bit",
    image.width, image.height, image.channels(), image.bit_depth());
let rgba: Vec<u8> = image.to_rgba8();          // or…
let f32s: Vec<f32> = image.to_f32_interleaved(); // 0.0..=1.0, native channels
```

Read dimensions, source bit depth, color information, and alpha presence without decoding pixels:

```rust
let data = std::fs::read("photo.heic")?;
let metadata = heif_oxide::read_metadata(&data)?;
println!("{}x{}, {}-bit", metadata.width, metadata.height, metadata.bit_depth);
```

For previews, decode the embedded thumbnail instead of the full picture.
iPhone photos carry a 312×416 thumbnail that decodes in about 7 ms, against
about 350 ms for the 24-megapixel picture. `decode_thumbnail` picks the
smallest thumbnail whose longer side is at least the size you ask for, and
returns `None` when there is none, so you can fall back to a full decode:

```rust
let preview = match heif_oxide::decode_thumbnail(&data, 256)? {
    Some(thumbnail) => thumbnail,          // stored size, not resampled
    None => heif_oxide::decode_bytes(&data)?,
};
```

`thumbnails(&data)` lists them (size, bit depth, alpha, colour) without
decoding.

## Decode limits

`decode_bytes` and `decode_file` use `Limits::default()`. Use
`decode_bytes_with(data: &[u8], limits: &Limits)` to customize the limits:

```rust
let data = std::fs::read("photo.heic")?;
let mut limits = heif_oxide::Limits::default();
limits.max_pixels = 24_000_000;
limits.max_grid_tiles = 256;
let image = heif_oxide::decode_bytes_with(&data, &limits)?;
```

`Limits` is non-exhaustive: construct it with `Default` and then set the
public fields rather than using a struct literal. It implements `Debug`
and `Clone`. All limits are `usize` values:

| Field | Default | Bounds |
| --- | --- | --- |
| `max_pixels` | `100_000_000` | Declared image size, actual HEVC pictures, grid tile aggregate and canvas. One HEVC picture is also capped at 35,651,584 pixels (the largest any HEVC level allows) |
| `max_grid_tiles` | `1024` | Number of tiles in a grid |
| `max_item_payload_bytes` | `256 * 1024 * 1024` (256 MiB) | Payload bytes assembled for one item |
| `max_picture_memory_bytes` | `512 * 1024 * 1024` (512 MiB) | HEVC decoder memory per picture |

Pixel limits are enforced against HEVC bitstream dimensions as well as
container declarations, so a small or spoofed `ispe` does not bypass them.
For grids, `max_pixels` counts the full, uncropped canvas and the aggregate
actual tile pixels, even when the declared output is much smaller.
The picture-memory limit is **per picture**, not a total budget for a decode:
parallel grid tiles, the assembled canvas, RGB output, and transforms can
consume additional memory. Alpha is best-effort; an auxiliary image that
fails decoding or exceeds its limits may be omitted.

`decode_thumbnail_with(data, min_long_edge, &limits)` applies the same limits
to thumbnail decodes. A thumbnail that exceeds them, or fails to decode for
any other reason, is passed over for the next larger one, and with none left
the call returns `Ok(None)` rather than an error.

Declared image sizes above `max_pixels` return
`HeifError::ImageTooLarge { width, height, max_pixels }`. HEVC decoder limit
violations may return `HeifError::Codec`; invalid grid aggregates and other
container resource violations return `HeifError::Invalid`. `HeifError` is
non-exhaustive, so downstream matches need a wildcard arm.

## What works

| Feature | Status |
| --- | --- |
| Single-picture `hvc1` items | ✅ rows decoded in parallel (wavefront) when the stream allows it |
| Grid-tiled images (every iPhone photo) | ✅ tiles decoded in parallel |
| 8-bit and 10-bit HEVC (Main / Main 10) | ✅ 10-bit → 16-bit output |
| 4:2:0, 4:4:4 and monochrome (4:0:0) | ✅ 4:4:4 decodes with full-resolution chroma (some edited iPhone photos use it); monochrome decodes to grey RGB; 4:2:2 is rejected |
| Orientation (`irot` / `imir` / `clap`) | ✅ applied in `ipma` order |
| BT.601 / BT.709 / BT.2020 and identity (GBR) matrices, full & limited range | ✅ unspecified matrices decode as BT.601, like libheif |
| Colour signalling from `colr` nclx, else the HEVC bitstream (SPS VUI) | ✅ iPhone photos carry only the latter |
| Display P3 → sRGB conversion (iPhone default) | ✅ linear-light 3×3 |
| Embedded thumbnails (`thmb`) | ✅ `decode_thumbnail`, with the thumbnail's own orientation and colour |
| Alpha auxiliary images | ✅ monochrome (what libheif writes), 4:2:0 or 4:4:4, at any bit depth |
| `idat`-stored payloads, multi-extent items | ✅ |
| `wasm32` targets | ✅ builds; decodes on a single thread there |
| Malformed input | errors, never panics (every parse is bounds-checked) |
| Hostile input (decompression bombs, spoofed sizes) | ✅ bounded by configurable [decode limits](#decode-limits) |

Output is always display-ready sRGB.

## What doesn't (yet)

- Encoding — there is no pure-Rust HEVC encoder to build on.
- AVIF (`av01`) and JPEG-in-HEIF payloads — rejected with a clear error
  naming the codec.
- Image sequences (track/`moov`-based files), identity-derived (`iden`)
  items, overlays (`iovl`), protected items, external data references.
- Multi-layer (`lhv1`) items. When the primary item is the `hvc1` base
  layer of a layered file, that base layer decodes.
- 4:2:2 streams are rejected with a clear error; `rust_h265` does not
  decode them.
- ICC profiles are reported (`ColorInfo::icc_present`) but not applied;
  PQ/HLG HDR transfers are not tone-mapped.

## Status

On the [Nokia HEIF conformance suite](https://github.com/nokiatech/heif_conformance),
47 of 63 files decode; the rest are rejected cleanly for the unsupported
features listed above. Tested against real iPhone photos.

The HEVC decoder is pure Rust. Its own benchmarks put `rust_h265` 0.5 at
roughly 1.5× slower than single-threaded FFmpeg on 8-bit video, and faster
on 10-bit. With grid tiles spread across cores, a 24-megapixel iPhone photo
decodes in about 0.35 s on a 20-thread desktop; expect proportionally longer
on fewer cores.

## Testing

`cargo test` exercises the container parser against hand-built boxes,
the colour pipeline against hand-computed reference values, and the full
decode path against tiny losslessly-encoded x265 fixtures (committed under
`testdata/`, generated from flat frames with exactly known plane values —
see `src/lib_tests.rs`).

It also decodes files written by libheif (a cropped, rotated grid with a
thumbnail, and a 10-bit picture with monochrome alpha) and compares the
pixels with libheif's own decode, within a small tolerance. The references
are committed, so the tests don't need libheif;
`testdata/make_libheif_fixtures.py` regenerates them.

## Changelog

See [CHANGELOG.md](CHANGELOG.md).

## License

MIT OR Apache-2.0, at your option.
