mod ascii_85;
pub(crate) mod ascii_hex;
#[cfg(feature = "images")]
mod ccitt;
#[cfg(feature = "images")]
mod dct;
#[cfg(feature = "images")]
mod jbig2;
#[cfg(feature = "images")]
mod jpx;
mod lzw_flate;
mod png;
mod predictor;
mod run_length;

use crate::Limits;
use crate::object::Dict;
use crate::object::Name;
use crate::object::dict::keys::*;
use crate::object::stream::{DecodeFailure, FilterResult, ImageDecodeParams};
use alloc::vec::Vec;
use core::ops::Deref;

/// Internal policy shared by rendering and lossless rewrite decoding.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeMode {
    Recover,
    Complete,
}

/// A data filter.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Filter {
    /// ASCII hexadecimal encoding.
    AsciiHexDecode,
    /// ASCII base-85 encoding.
    Ascii85Decode,
    /// Lempel-Ziv-Welch (LZW) compression.
    LzwDecode,
    /// DEFLATE compression (zlib/gzip).
    FlateDecode,
    /// Run-length encoding compression.
    RunLengthDecode,
    /// CCITT Group 3 or Group 4 fax compression.
    CcittFaxDecode,
    /// JBIG2 compression for bi-level images.
    Jbig2Decode,
    /// JPEG (DCT) compression.
    DctDecode,
    /// JPEG 2000 compression.
    JpxDecode,
    /// Encryption filter.
    Crypt,
}

impl Filter {
    pub(crate) fn from_name(name: Name<'_>) -> Option<Self> {
        match name.deref() {
            ASCII_HEX_DECODE | ASCII_HEX_DECODE_ABBREVIATION => Some(Self::AsciiHexDecode),
            ASCII85_DECODE | ASCII85_DECODE_ABBREVIATION => Some(Self::Ascii85Decode),
            LZW_DECODE | LZW_DECODE_ABBREVIATION => Some(Self::LzwDecode),
            FLATE_DECODE | FLATE_DECODE_ABBREVIATION => Some(Self::FlateDecode),
            RUN_LENGTH_DECODE | RUN_LENGTH_DECODE_ABBREVIATION => Some(Self::RunLengthDecode),
            CCITTFAX_DECODE | CCITTFAX_DECODE_ABBREVIATION => Some(Self::CcittFaxDecode),
            JBIG2_DECODE => Some(Self::Jbig2Decode),
            DCT_DECODE | DCT_DECODE_ABBREVIATION => Some(Self::DctDecode),
            JPX_DECODE => Some(Self::JpxDecode),
            CRYPT => Some(Self::Crypt),
            _ => None,
        }
    }

    /// Decode one lossless byte filter, requiring a complete encoded member.
    ///
    /// Rendering recovery, ignored trailing binary bytes, and implicit partial
    /// output are not sufficient evidence for lossless rewriting. Image and
    /// encryption filters are intentionally outside this contract.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid, incomplete, unsupported, or oversized member.
    pub fn decode_complete_lossless(
        self,
        data: &[u8],
        params: &Dict<'_>,
        limit: crate::Limit<usize>,
    ) -> Result<Vec<u8>, DecodeFailure> {
        self.decode_lossless(data, params, limit, DecodeMode::Complete)
            .ok_or(DecodeFailure::StreamDecode)
    }

    fn decode_lossless(
        self,
        data: &[u8],
        params: &Dict<'_>,
        limit: crate::Limit<usize>,
        mode: DecodeMode,
    ) -> Option<Vec<u8>> {
        match self {
            Self::AsciiHexDecode => ascii_hex::decode(data, limit, mode),
            Self::Ascii85Decode => ascii_85::decode(data, limit, mode),
            Self::RunLengthDecode => run_length::decode(data, limit, mode),
            Self::LzwDecode => lzw_flate::lzw::decode(data, params, limit, mode),
            Self::FlateDecode => lzw_flate::flate::decode(data, params, limit, mode),
            _ => None,
        }
    }

    pub(crate) fn apply(
        &self,
        data: &[u8],
        params: &Dict<'_>,
        #[cfg_attr(not(feature = "images"), allow(unused))] image_params: &ImageDecodeParams,
        limits: Limits,
    ) -> Result<FilterResult<'static>, DecodeFailure> {
        let limit = limits.max_decoded_stream_size;
        let result =
            match self {
                Self::AsciiHexDecode
                | Self::Ascii85Decode
                | Self::RunLengthDecode
                | Self::LzwDecode
                | Self::FlateDecode => self
                    .decode_lossless(data, params, limit, DecodeMode::Recover)
                    .map(FilterResult::from_data)
                    .ok_or(DecodeFailure::StreamDecode),
                #[cfg(feature = "images")]
                Self::DctDecode => dct::decode(data, params, image_params, limits)
                    .ok_or(DecodeFailure::ImageDecode),
                #[cfg(feature = "images")]
                Self::CcittFaxDecode => ccitt::decode(data, params, image_params, limits)
                    .ok_or(DecodeFailure::ImageDecode),
                #[cfg(feature = "images")]
                Self::Jbig2Decode => jbig2::decode(data, params, image_params, limits)
                    .ok_or(DecodeFailure::ImageDecode),
                #[cfg(feature = "images")]
                Self::JpxDecode => {
                    jpx::decode(data, image_params, limits).ok_or(DecodeFailure::ImageDecode)
                }
                #[cfg(not(feature = "images"))]
                Self::DctDecode | Self::CcittFaxDecode | Self::Jbig2Decode | Self::JpxDecode => {
                    Err(DecodeFailure::ImageDecode)
                }
                _ => Err(DecodeFailure::StreamDecode),
            }?;
        if !limit.permits(result.data.len()) {
            return Err(DecodeFailure::StreamDecode);
        }
        Ok(result)
    }
}
