# Changelog

## 0.4.0 — 2026-12-22

No API changes: upgrading means changing `heif-oxide = "0.3"` to `"0.4"`.
The minor version marks a change in decoded output for files with
monochrome alpha, which is most files that have alpha: they now come back
with their alpha channel. Their colour, and files without alpha, decode
as in 0.3.0.

### Added

- Monochrome (4:0:0) HEVC decodes, now that `rust_h265` does:
  - Monochrome alpha, which is how libheif and most other writers store
    alpha. Files whose alpha was skipped before now decode as `Rgba8` /
    `Rgba16` instead of `Rgb8` / `Rgb16`.
  - Monochrome pictures and grids of them, as grey RGB (R = G = B), with
    the usual full/limited range handling.

### Changed

- `rust_h265` updated from 0.4.1 to 0.5.0. It rejects some damaged
  streams that 0.4 decoded with wrong state, as FFmpeg does.

## 0.3.0 — 2026-12-20

No API changes: upgrading means changing `heif-oxide = "0.2"` to `"0.3"`.
The minor version marks a change in decoded pixels for files that declare
no colour matrix, or an unspecified one (see below). iPhone photos signal
their colour in the HEVC bitstream and decode exactly as in 0.2.1.

### Changed

- Files that declare no colour information, and nclx or VUI matrices that
  are unspecified or unsupported, now decode with the BT.601 matrix rather
  than BT.709, as libheif does. `Nclx::default()` reports matrix 6. Pixel
  output changes for such files.
- Single pictures of a megapixel or more (non-grid files) decode on
  several threads: rust_h265 splits the picture's CTB rows when the stream
  uses wavefront parallel processing (x265's default). A 12 MP single
  picture decodes about twice as fast. Small pictures such as thumbnails
  stay on one thread. A corrupt picture decoded this way is decoded to its
  end before the error is returned.
- An item without `ispe` (which the spec requires, but some writers omit)
  takes its size from the HEVC SPS. `read_metadata` now accepts such files,
  and the pixel limit applies to them before decoding (`ImageTooLarge`
  rather than a `Codec` error from the decoder). This includes grid tiles.

### Fixed

- Matrix coefficients 0 (identity, used by lossless 4:4:4 encodes) decodes
  as GBR instead of as BT.709 YCbCr.
- Chroma coded at a different bit depth from luma is scaled by its own
  depth.
- `read_metadata` reports the bit depth from the SPS rather than the
  `hvcC` record, and rejects items with more than four transforms, as
  decoding does.

## 0.2.1 — 2026-12-20

### Added

- Embedded-thumbnail decoding. `decode_thumbnail(data, min_long_edge)`
  decodes the smallest `thmb` thumbnail of the primary image whose longer
  side is at least `min_long_edge`, display-ready like `decode_bytes` (its
  own crop, orientation, colour and alpha applied), or returns `Ok(None)`
  so the caller can fall back to a full decode. `decode_thumbnail_with`
  takes `Limits`; `thumbnails(data)` lists them without decoding. On a
  24 MP iPhone photo the 312×416 thumbnail decodes in about 7 ms. (#15)
- 4:4:4 decoding. The colour pipeline, grid canvas and tile blit follow the
  stream's chroma format, so 4:4:4 pictures and grids of 4:4:4 tiles decode
  with one chroma sample per pixel. 4:2:2 is still rejected with a clear
  error, and a grid that mixes chroma formats is invalid. (#14, thanks
  @JensWalter)

## 0.2.0 — 2026-11-20

### Breaking changes

- `HeifError` is now non-exhaustive and has a new variant,
  `ImageTooLarge { width, height, max_pixels }`. Downstream error matches
  need a wildcard arm.
- A grid item and each of its tiles must carry an `ispe` property, as the
  specification requires. Files that omit it are rejected.
- Files are rejected when the primary item has more than four transform
  properties (`clap`/`irot`/`imir`), or a grid references the same tile
  twice.

### Added

- `decode_bytes_with(data, &Limits)` decodes with caller-supplied resource
  limits. `decode_bytes` and `decode_file` use `Limits::default()`.
- Non-exhaustive `Limits` with public `usize` fields: `max_pixels`
  (100,000,000), `max_grid_tiles` (1024), `max_item_payload_bytes` (256 MiB),
  and `max_picture_memory_bytes` (512 MiB). Construct with
  `Limits::default()` and modify fields; `Debug` and `Clone` are also
  implemented. (#2, thanks @stephenjudkins; #11)

### Security

- Enforce pixel and picture-memory limits in the HEVC decoder using actual
  bitstream dimensions, including grid tiles and best-effort auxiliary
  alpha, rather than trusting container `ispe` declarations. HEVC limit
  violations may return `HeifError::Codec`. A single HEVC picture stays
  capped at 35,651,584 pixels (the largest any HEVC level allows) even when
  `max_pixels` is higher, as in 0.1.1.
- Bound declared image sizes before decoding, grid tile counts, aggregate
  tile pixels, canvas pixels, and assembled item payloads. Grid limits count
  actual aggregate tile pixels and the full canvas before cropping, even
  with understated `ispe` declarations. Invalid declared grid aggregates
  remain `HeifError::Invalid` errors.
- The picture-memory limit applies per HEVC picture, not to the total
  memory used by a decode or by concurrently decoded grid tiles.

## 0.1.1 — 2026-11-18

### Fixed

- Files without a `colr` nclx box now take sample range, matrix and
  primaries from the HEVC bitstream (SPS VUI) instead of assuming
  limited-range BT.709. iPhone photos, which carry only an ICC profile,
  were decoding with crushed shadows, clipped highlights and no Display P3
  to sRGB conversion. A container nclx still takes precedence. (#3)
- `imir` mirror axis: axis 0 exchanges top and bottom, axis 1 exchanges
  left and right, matching libheif. The two were swapped. (#6)

### Added

- `read_metadata`: dimensions, bit depth, alpha presence and colour
  information without decoding pixels. (#5)
- `wasm32` targets decode on a single thread instead of trying to spawn
  threads. (#4)

### Changed

- `rust_h265` updated from 0.1 to 0.4.1. The minimum supported Rust version
  is now 1.88. 4:4:4 streams are rejected with a clear error. (#8)
- The Display P3 / BT.2020 to sRGB conversion uses interpolated lookup
  tables for the sRGB curves.

Pixel output changes for every file affected by the two fixes.

## 0.1.0 — 2026-07-27

Initial release.
