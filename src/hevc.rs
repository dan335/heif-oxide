//! HEVC glue: `hvcC` configuration parsing and item codestream decoding.
//!
//! A HEIF `hvc1` item stores its VPS/SPS/PPS parameter sets inside the
//! `hvcC` property (HEVCDecoderConfigurationRecord, ISO/IEC 14496-15 §8.3.3)
//! and its slice NAL units as a **length-prefixed** stream in `mdat`. The
//! `rust_h265` decoder consumes Annex B (start-code delimited) NAL units, so
//! this module rebuilds an Annex B stream — parameter sets first, then the
//! item's NALs with each length prefix replaced by a start code — and runs
//! the decoder over it.

use rust_h265::{parse_annex_b, DecodeLimits, Decoder, Frame};

use crate::bytes::Reader;
use crate::error::HeifError;
use crate::sps::{self, Sps};

/// The parts of an `hvcC` record the decoder needs.
pub struct HvcConfig {
    /// Luma bit depth the record declares (`bitDepthLumaMinus8 + 8`). The
    /// SPS is authoritative; this is the fallback when it cannot be read.
    pub bit_depth: u8,
    /// Byte width of each NAL length prefix in the item payload
    /// (`lengthSizeMinusOne + 1`; 1, 2 or 4).
    pub nal_length_size: u8,
    /// Parameter-set NAL units (VPS, SPS, PPS, and any prefix SEI), in
    /// record order, without start codes or length prefixes.
    pub parameter_sets: Vec<Vec<u8>>,
}

impl HvcConfig {
    /// The record's first base-layer SPS, if it carries one that parses.
    pub fn sps(&self) -> Option<Sps> {
        self.parameter_sets
            .iter()
            .find(|nal| sps::is_sps(nal))
            .and_then(|nal| sps::parse(nal))
    }

    /// Luma bit depth: the SPS's, else what the record itself declares.
    pub fn luma_bit_depth(&self) -> u8 {
        self.sps().map_or(self.bit_depth, |sps| sps.bit_depth_luma)
    }
}

/// Parse an HEVCDecoderConfigurationRecord.
pub fn parse_hvcc(record: &[u8]) -> Result<HvcConfig, HeifError> {
    let mut r = Reader::new(record, "hvcC");
    // Fixed-layout preamble (ISO 14496-15 §8.3.3.1):
    //   [0]      configurationVersion (= 1)
    //   [1..17]  profile/tier/level, constraint flags, chroma format
    //   [17]     …(5 bits)… | bitDepthLumaMinus8 (3 bits)
    //   [18..21] chroma bit depth, frame rate
    //   [21]     …(6 bits)… | lengthSizeMinusOne (2 bits)
    //   [22]     numOfArrays
    let version = r.u8()?;
    if version != 1 {
        return Err(HeifError::Invalid(format!(
            "hvcC configurationVersion {version} (expected 1)"
        )));
    }
    r.skip(16)?;
    let bit_depth = (r.u8()? & 0x7) + 8;
    r.skip(3)?;
    let nal_length_size = (r.u8()? & 0x3) + 1;
    let num_arrays = r.u8()?;
    let mut parameter_sets = Vec::new();
    for _ in 0..num_arrays {
        // array_completeness (1) | reserved (1) | NAL_unit_type (6)
        let _type_byte = r.u8()?;
        let num_nalus = r.u16()?;
        for _ in 0..num_nalus {
            let len = r.u16()? as usize;
            parameter_sets.push(r.bytes(len)?.to_vec());
        }
    }
    Ok(HvcConfig {
        bit_depth,
        nal_length_size,
        parameter_sets,
    })
}

/// Convert an `hvcC` config + length-prefixed item payload into one Annex B
/// stream: `startcode paramset ... startcode nal ...`.
pub fn build_annex_b(config: &HvcConfig, item_payload: &[u8]) -> Result<Vec<u8>, HeifError> {
    const START_CODE: [u8; 4] = [0, 0, 0, 1];
    let mut stream = Vec::with_capacity(
        item_payload.len()
            + config
                .parameter_sets
                .iter()
                .map(|p| p.len() + 4)
                .sum::<usize>()
            + 64,
    );
    for ps in &config.parameter_sets {
        stream.extend_from_slice(&START_CODE);
        stream.extend_from_slice(ps);
    }
    let mut r = Reader::new(item_payload, "hvc1 item payload");
    while r.remaining() > 0 {
        let len = match config.nal_length_size {
            1 => r.u8()? as usize,
            2 => r.u16()? as usize,
            4 => r.u32()? as usize,
            n => {
                return Err(HeifError::Invalid(format!(
                    "hvcC NAL length size {n} (expected 1, 2 or 4)"
                )))
            }
        };
        stream.extend_from_slice(&START_CODE);
        stream.extend_from_slice(r.bytes(len)?);
    }
    Ok(stream)
}

/// Pixel bound for one coded picture.
///
/// `Limits::max_pixels` also bounds whole grid canvases, which can
/// legitimately be larger than any single coded picture. One HEVC picture
/// never exceeds the decoder's own default (35,651,584 luma samples, the
/// largest picture size of any HEVC level), so a larger `max_pixels` must not
/// raise the per-picture bound above it.
pub fn max_picture_pixels(limits: &crate::Limits) -> u64 {
    (limits.max_pixels as u64).min(DecodeLimits::default().max_picture_pixels)
}

/// Decode a single still picture from an Annex B stream, returning the first
/// output frame (a HEIF item is exactly one coded picture).
///
/// With `threads` above 1 the decoder splits the picture's CTB rows across
/// threads (wavefront parallel processing, when the stream enables it).
/// Grid tiles are already decoded in parallel, so they pass 1.
pub fn decode_first_frame(
    annex_b: &[u8],
    limits: &crate::Limits,
    threads: usize,
) -> Result<Frame, HeifError> {
    let codec_error = |e: rust_h265::DecodeError| HeifError::Codec(e.to_string());
    let nals = parse_annex_b(annex_b);
    if nals.is_empty() {
        return Err(HeifError::Codec("no NAL units in item payload".into()));
    }
    let mut decoder = Decoder::with_limits(DecodeLimits {
        max_picture_pixels: max_picture_pixels(limits),
        max_picture_memory_bytes: limits.max_picture_memory_bytes as u64,
    })
    .with_threads(threads);
    for nal in &nals {
        if let Some(frame) = decoder.decode_nal(nal).map_err(codec_error)? {
            return Ok(frame);
        }
    }
    let frame = decoder.flush();
    // With threads, slice data errors surface only once decoding finishes.
    if let Some(e) = decoder.next_error() {
        return Err(codec_error(e));
    }
    frame.ok_or_else(|| HeifError::Codec("decoder produced no frame".into()))
}
