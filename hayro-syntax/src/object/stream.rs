//! Streams.

use crate::Limits;
use crate::crypto::DecryptionTarget;
use crate::filter::{DecodeMode, Filter};
use crate::object::Dict;
use crate::object::Name;
use crate::object::dict::keys::{DECODE_PARMS, DP, F, FILTER, IDENTITY, LENGTH, NAME, TYPE, XREF};
use crate::object::{Array, ObjectIdentifier};
use crate::object::{Object, ObjectLike, ObjectRefLike};
use crate::reader::Reader;
use crate::reader::{Readable, ReaderContext, ReaderExt, Skippable};
use crate::trivia::is_white_space_character;
use crate::util::find_needle;
use alloc::borrow::Cow;
use alloc::vec::Vec;
use core::fmt::{Debug, Display, Formatter};
use smallvec::SmallVec;

struct FiltersAndParams<'a> {
    filters: SmallVec<[Filter; 2]>,
    params: SmallVec<[Dict<'a>; 2]>,
}

/// A stream of arbitrary data.
#[derive(Clone)]
pub struct Stream<'a> {
    dict: Dict<'a>,
    data: &'a [u8],
}

/// Decode standalone stream bytes using a serialized stream dictionary.
///
/// This is intended for copy-on-write/editing layers that already own the
/// encoded payload and filter dictionary but do not have a source [`Pdf`](crate::Pdf)
/// stream object. The dictionary must be a complete PDF dictionary object such
/// as `<< /Filter /FlateDecode >>`.
pub fn decode_standalone_stream(dictionary: &[u8], data: &[u8]) -> Result<Vec<u8>, DecodeFailure> {
    let dict = Reader::new(dictionary)
        .read_without_context::<Dict<'_>>()
        .ok_or(DecodeFailure::Unknown)?;
    Stream::new(data, dict).decoded().map(Cow::into_owned)
}

/// Decode one complete lossless byte-filter member from a standalone
/// dictionary with a scalar `/Filter` name and optional direct `/DecodeParms`.
///
/// Unlike renderer decoding, this rejects incomplete compressed members,
/// invalid predictor rows, and trailing data that the codec would discard.
/// The caller may use this for each already-resolved stage of a filter chain.
/// Image codecs and encryption are not covered by this lossless contract.
///
/// # Errors
///
/// Returns an error if the dictionary, codec, parameters, or encoded member
/// are invalid, unsupported, or exceed the default decoded-stream limit.
pub fn decode_standalone_lossless_filter(
    dictionary: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, DecodeFailure> {
    let (filter, params) = standalone_filter(dictionary)?;
    filter.decode_complete_lossless(data, &params, Limits::DEFAULT.max_decoded_stream_size)
}

/// Decode one image codec without rendering recovery, retaining the actual
/// output dimensions, sample depth, color channel count and embedded alpha.
/// The caller must reconcile those properties with the PDF image dictionary
/// before using the samples as transformation evidence.
///
/// # Errors
///
/// Returns an error for an invalid or unsupported image codec, parameters,
/// or image that violates the configured decoding limits.
pub fn decode_standalone_complete_image_filter(
    dictionary: &[u8],
    data: &[u8],
    image_params: &ImageDecodeParams,
) -> Result<FilterResult<'static>, DecodeFailure> {
    let (filter, params) = standalone_filter(dictionary)?;
    if !matches!(
        filter,
        Filter::DctDecode | Filter::CcittFaxDecode | Filter::Jbig2Decode | Filter::JpxDecode
    ) {
        return Err(DecodeFailure::ImageDecode);
    }
    filter.apply(
        data,
        &params,
        image_params,
        Limits::DEFAULT,
        DecodeMode::Complete,
    )
}

fn standalone_filter(dictionary: &[u8]) -> Result<(Filter, Dict<'_>), DecodeFailure> {
    use crate::object::MaybeRef;
    let mut reader = Reader::new(dictionary);
    let dict = reader
        .read_without_context::<Dict<'_>>()
        .ok_or(DecodeFailure::Unknown)?;
    reader.skip_white_spaces_and_comments();
    if reader.read_byte().is_some()
        || [F, DP, b"FFilter".as_slice(), b"FDecodeParms".as_slice()]
            .into_iter()
            .any(|key| dict.contains_key(key))
    {
        return Err(DecodeFailure::StreamDecode);
    }
    let Some(MaybeRef::NotRef(Object::Name(name))) = dict.get_raw::<Object<'_>>(FILTER) else {
        return Err(DecodeFailure::StreamDecode);
    };
    let filter = Filter::from_name(name).ok_or(DecodeFailure::StreamDecode)?;
    let params = match dict.get_raw::<Object<'_>>(DECODE_PARMS) {
        Some(MaybeRef::NotRef(Object::Dict(params))) => params,
        Some(MaybeRef::NotRef(Object::Null(_))) => Dict::default(),
        None if !dict.contains_key(DECODE_PARMS) => Dict::default(),
        _ => return Err(DecodeFailure::StreamDecode),
    };
    Ok((filter, params))
}

/// Decode standalone image-stream bytes with explicit image metadata.
///
/// Image filters such as DCT, JPX, JBIG2, and CCITT need dimensions and
/// component information that are normally supplied by the containing image
/// `XObject`. Copy-on-write callers can provide that metadata here without
/// constructing a complete [`Pdf`](crate::Pdf).
pub fn decode_standalone_image_stream(
    dictionary: &[u8],
    data: &[u8],
    image_params: &ImageDecodeParams,
) -> Result<Vec<u8>, DecodeFailure> {
    let dict = Reader::new(dictionary)
        .read_without_context::<Dict<'_>>()
        .ok_or(DecodeFailure::Unknown)?;
    Stream::new(data, dict)
        .decoded_image(image_params)
        .map(|result| result.data.into_owned())
}

impl PartialEq for Stream<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.dict == other.dict && self.data == other.data
    }
}

/// Additional parameters for decoding images.
#[derive(Clone, PartialEq, Default)]
pub struct ImageDecodeParams {
    /// Whether the color space of the image is an indexed color space.
    pub is_indexed: bool,
    /// The bits per component of the image, if that information is available.
    pub bpc: Option<u8>,
    /// The components per channel of the image, if that information is available.
    pub num_components: Option<u8>,
    /// A hint for the desired image dimensions.
    pub target_dimension: Option<(u32, u32)>,
    /// The width of the image as indicated by the image dictionary.
    pub width: u32,
    /// The height of the image as indicated by the image dictionary.
    pub height: u32,
}

impl<'a> Stream<'a> {
    pub(crate) fn new(data: &'a [u8], dict: Dict<'a>) -> Self {
        Self { dict, data }
    }

    fn filters_and_params(&self) -> FiltersAndParams<'a> {
        let mut collected_filters = SmallVec::new();
        let mut collected_params = SmallVec::new();

        if let Some(filter) = self
            .dict
            .get::<Name<'_>>(F)
            .or_else(|| self.dict.get::<Name<'_>>(FILTER))
            .and_then(Filter::from_name)
        {
            let params = self
                .dict
                .get::<Dict<'_>>(DP)
                .or_else(|| self.dict.get::<Dict<'_>>(DECODE_PARMS))
                .unwrap_or_default();

            collected_filters.push(filter);
            collected_params.push(params);
        } else if let Some(filters) = self
            .dict
            .get::<Array<'_>>(F)
            .or_else(|| self.dict.get::<Array<'_>>(FILTER))
        {
            let filters = filters.iter::<Name<'_>>().map(Filter::from_name);
            let mut params = self
                .dict
                .get::<Array<'_>>(DP)
                .or_else(|| self.dict.get::<Array<'_>>(DECODE_PARMS))
                .map(|a| a.iter::<Object<'_>>());

            for filter in filters {
                let params = params
                    .as_mut()
                    .and_then(|p| p.next())
                    .and_then(|p| p.into_dict())
                    .unwrap_or_default();

                if let Some(filter) = filter {
                    collected_filters.push(filter);
                    collected_params.push(params);
                }
            }
        }

        FiltersAndParams {
            filters: collected_filters,
            params: collected_params,
        }
    }

    /// Return the decrypted but undecoded data of the stream.
    pub fn raw_data(&self) -> Cow<'a, [u8]> {
        let ctx = self.dict.ctx();

        if ctx.xref().needs_decryption(ctx)
            && self.dict.get::<Name<'_>>(TYPE).as_deref() != Some(XREF)
        {
            let crypt_filter = self.crypt_filter();
            let target = match &crypt_filter {
                Some(name) => DecryptionTarget::Named(name),
                None => DecryptionTarget::Stream,
            };

            match self.dict.obj_id() {
                Some(obj_id) => Cow::Owned(
                    ctx.xref()
                        .decrypt(obj_id, self.data, target)
                        // TODO: MAybe an error would be better?
                        .unwrap_or_default(),
                ),
                None => Cow::Borrowed(self.data),
            }
        } else {
            Cow::Borrowed(self.data)
        }
    }

    /// Return the raw, underlying dictionary of the stream.
    pub fn dict(&self) -> &Dict<'a> {
        &self.dict
    }

    /// Return the object identifier of the stream.
    pub fn obj_id(&self) -> ObjectIdentifier {
        self.dict
            .obj_id()
            .unwrap_or_else(|| ObjectIdentifier::new(0, 0))
    }

    /// Return the filters that are applied to the stream.
    pub fn filters(&self) -> SmallVec<[Filter; 2]> {
        self.filters_and_params().filters
    }

    /// Resource limits governing this stream.
    pub fn limits(&self) -> Limits {
        self.dict.ctx().xref().limits()
    }

    /// Return the decoded data of the stream.
    pub fn decoded(&self) -> Result<Cow<'a, [u8]>, DecodeFailure> {
        self.decoded_image(&ImageDecodeParams::default())
            .map(|r| r.data)
    }

    /// Return the decoded data of a stream that doesn't use an image filter.
    pub fn decoded_data(&self) -> Result<Cow<'a, [u8]>, DecodeFailure> {
        if self.filters().iter().any(|filter| {
            matches!(
                filter,
                Filter::DctDecode
                    | Filter::JpxDecode
                    | Filter::Jbig2Decode
                    | Filter::CcittFaxDecode
            )
        }) {
            return Err(DecodeFailure::ImageDecode);
        }

        self.decoded()
    }

    /// Return the decoded data of the stream, with image metadata if available.
    pub fn decoded_image(
        &self,
        image_params: &ImageDecodeParams,
    ) -> Result<FilterResult<'a>, DecodeFailure> {
        if matches!(
            self.dict.get::<Object<'_>>(F),
            Some(Object::String(_) | Object::Dict(_))
        ) {
            return Err(DecodeFailure::StreamDecode);
        }

        let data = self.raw_data();
        let filters_and_params = self.filters_and_params();
        let limits = self.limits();

        let mut current: Option<FilterResult<'a>> = None;

        for (i, (filter, params)) in filters_and_params
            .filters
            .iter()
            .zip(filters_and_params.params.iter())
            .enumerate()
        {
            if i == 0 && *filter == Filter::Crypt {
                continue;
            }

            let new = filter.apply(
                current.as_ref().map(|c| c.data.as_ref()).unwrap_or(&data),
                params,
                image_params,
                limits,
                DecodeMode::Recover,
            )?;
            current = Some(new);
        }

        let decoded = current.unwrap_or(FilterResult {
            data,
            image_data: None,
        });
        if !limits.max_decoded_stream_size.permits(decoded.data.len()) {
            return Err(DecodeFailure::StreamDecode);
        }
        Ok(decoded)
    }

    fn crypt_filter(&self) -> Option<Name<'a>> {
        let FiltersAndParams { filters, params } = self.filters_and_params();

        (filters.first() == Some(&Filter::Crypt)).then(|| {
            params
                .first()
                .and_then(|params| params.get::<Name<'a>>(NAME))
                .unwrap_or(Name::new_unescaped(IDENTITY))
        })
    }
}

impl Debug for Stream<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "Stream (len: {:?})", self.data.len())
    }
}

impl Display for Stream<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "Stream (len: {})", self.data.len())
    }
}

impl Skippable for Stream<'_> {
    fn skip(_: &mut Reader<'_>, _: bool) -> Option<()> {
        // A stream can never appear in a dict/array, so it should never be skipped.

        None
    }
}

impl<'a> Readable<'a> for Stream<'a> {
    fn read(_: &mut Reader<'a>, _: &ReaderContext<'a>) -> Option<Self> {
        None
    }

    fn read_indirect(r: &mut Reader<'a>, ctx: &ReaderContext<'a>) -> Option<Self> {
        let dict = r.read_with_context::<Dict<'_>>(ctx)?;
        let offset = r.offset();
        parse_proper(r, &dict).or_else(|| {
            r.jump(offset);
            parse_fallback(r, &dict)
        })
    }
}

#[derive(Debug, Copy, Clone)]
/// A failure that can occur during decoding a data stream.
pub enum DecodeFailure {
    /// An image stream failed to decode.
    ImageDecode,
    /// A data stream failed to decode.
    StreamDecode,
    /// A failure occurred while decrypting a file.
    Decryption,
    /// An unknown failure occurred.
    Unknown,
}

/// An image color space.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ImageColorSpace {
    /// Grayscale color space.
    Gray,
    /// RGB color space.
    Rgb,
    /// CMYK color space.
    Cmyk,
    /// An unknown color space.
    Unknown(u8),
}

impl ImageColorSpace {
    /// Number of decoded color components per pixel.
    pub const fn num_components(self) -> u8 {
        match self {
            Self::Gray => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
            Self::Unknown(count) => count,
        }
    }
}

/// Additional data that is extracted from some image streams.
#[derive(Debug, PartialEq, Eq)]
pub struct ImageData {
    /// An optional alpha channel of the image.
    pub alpha: Option<Vec<u8>>,
    /// The color space of the image.
    pub color_space: Option<ImageColorSpace>,
    /// The bits per component of the image.
    pub bits_per_component: u8,
    /// The width of the image.
    pub width: u32,
    /// The height of the image.
    pub height: u32,
}

/// The result of applying a filter.
pub struct FilterResult<'a> {
    /// The decoded data.
    pub data: Cow<'a, [u8]>,
    /// Additional data that is extracted from JPX image streams.
    pub image_data: Option<ImageData>,
}

impl FilterResult<'_> {
    pub(crate) fn from_data(data: Vec<u8>) -> Self {
        Self {
            data: Cow::Owned(data),
            image_data: None,
        }
    }
}

fn parse_proper<'a>(r: &mut Reader<'a>, dict: &Dict<'a>) -> Option<Stream<'a>> {
    let length = dict.get::<u32>(LENGTH)?;

    r.skip_white_spaces_and_comments();
    r.forward_tag(b"stream")?;
    skip_blanks_before_eol(r);
    r.forward_tag(b"\n")
        .or_else(|| r.forward_tag(b"\r\n"))
        .or_else(|| r.forward_tag(b"\r"))?;
    let data = r.read_bytes(length as usize)?;
    r.skip_white_spaces();
    r.forward_tag(b"endstream")?;

    Some(Stream::new(data, dict.clone()))
}

fn parse_fallback<'a>(r: &mut Reader<'a>, dict: &Dict<'a>) -> Option<Stream<'a>> {
    r.skip_white_spaces_and_comments();
    r.forward_tag(b"stream")?;
    skip_blanks_before_eol(r);

    r.forward_tag(b"\n")
        .or_else(|| r.forward_tag(b"\r\n"))
        // Technically not allowed, but no reason to not try it.
        .or_else(|| r.forward_tag(b"\r"))?;

    // TODO: This search can take quadratic time in total when many streams with a wrong length
    // have no `endstream` after them, or only a distant one.
    let tail = r.tail()?;
    let endstream_offset = find_needle(tail, b"endstream")?;
    let data_end = trim_trailing_ascii_whitespace(&tail[..endstream_offset]);
    let data = tail.get(..data_end)?;

    r.read_bytes(endstream_offset)?;
    r.skip_white_spaces();
    r.forward_tag(b"endstream")?;

    Some(Stream::new(data, dict.clone()))
}

fn trim_trailing_ascii_whitespace(data: &[u8]) -> usize {
    let mut end = data.len();

    while data
        .get(end.wrapping_sub(1))
        .copied()
        .is_some_and(is_white_space_character)
    {
        end -= 1;
    }

    end
}

impl<'a> TryFrom<Object<'a>> for Stream<'a> {
    type Error = ();

    fn try_from(value: Object<'a>) -> Result<Self, Self::Error> {
        match value {
            Object::Stream(s) => Ok(s),
            _ => Err(()),
        }
    }
}

impl<'a> ObjectLike<'a> for Stream<'a> {}
impl<'a> ObjectRefLike<'a> for Stream<'a> {
    fn cast_ref<'b>(obj: &'b Object<'a>) -> Option<&'b Self> {
        match obj {
            Object::Stream(stream) => Some(stream),
            _ => None,
        }
    }
}

fn skip_blanks_before_eol(r: &mut Reader<'_>) {
    while matches!(r.peek_byte(), Some(b' ' | b'\t')) {
        r.read_byte();
    }
}

#[cfg(test)]
mod tests {
    use crate::object::Stream;
    use crate::reader::Reader;
    use crate::reader::{ReaderContext, ReaderExt};

    #[test]
    fn display() {
        let mut reader = Reader::new(b"<< /Length 3 >> stream\nabc\nendstream");
        let stream = reader
            .read_indirect::<Stream<'_>>(&ReaderContext::dummy())
            .unwrap();

        assert_eq!(format!("{stream}"), "Stream (len: 3)");
    }

    #[test]
    fn stream() {
        let data = b"<< /Length 10 >> stream\nabcdefghij\nendstream";
        let mut r = Reader::new(data);
        let stream = r
            .read_indirect::<Stream<'_>>(&ReaderContext::dummy())
            .unwrap();

        assert_eq!(stream.data, b"abcdefghij");
    }

    #[test]
    fn stream_fallback() {
        let data = b"<< /Length 999 >> stream\nabcdefghij\nendstream";
        let mut r = Reader::new(data);
        let stream = r
            .read_indirect::<Stream<'_>>(&ReaderContext::dummy())
            .unwrap();

        assert_eq!(stream.data, b"abcdefghij");
    }

    #[test]
    fn stream_with_external_file() {
        let data = b"<< /Length 3 /F (data.bin) >> stream\nabc\nendstream";
        let mut r = Reader::new(data);
        let stream = r
            .read_indirect::<Stream<'_>>(&ReaderContext::dummy())
            .unwrap();

        assert_eq!(stream.data, b"abc");
        assert!(stream.dict().contains_key(crate::object::dict::keys::F));
        assert!(stream.decoded().is_err());
    }

    #[test]
    fn standalone_stream_decodes_filter_chain() {
        let result = super::decode_standalone_stream(
            b"<< /Filter [/ASCIIHexDecode /RunLengthDecode] >>",
            b"0241424380>",
        )
        .unwrap();
        assert_eq!(result, b"ABC");
        assert!(super::decode_standalone_stream(b"not a dictionary", b"").is_err());
    }

    #[test]
    fn complete_lossless_filters_require_terminators_and_preserve_decoded_bytes() {
        use super::decode_standalone_lossless_filter as complete;
        type Case<'a> = (&'a [u8], &'a [u8], &'a [u8], &'a [&'a [u8]]);
        let cases: &[Case<'_>] = &[
            (
                b"<< /Filter /ASCIIHexDecode >>",
                b"4142> \n",
                b"AB",
                &[b"4142", b"4142>junk", b"4g>"],
            ),
            (
                b"<< /Filter /ASCII85Decode >>",
                b"z~>",
                &[0, 0, 0, 0],
                &[b"z", b"z~", b"!!z~>", b"z~>!"],
            ),
            (
                b"<< /Filter /RunLengthDecode >>",
                &[1, b'A', b'B', 128],
                b"AB",
                &[&[1, b'A'], &[1, b'A', b'B'], &[1, b'A', b'B', 128, 0]],
            ),
            (
                b"<< /Filter /LZWDecode >>",
                &[0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01],
                b"-----A---B",
                &[
                    &[0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85],
                    &[0x20, 0xC0, 0x40],
                ],
            ),
        ];
        for (dictionary, encoded, expected, malformed) in cases {
            assert_eq!(complete(dictionary, encoded).unwrap(), *expected);
            for encoded in *malformed {
                assert!(
                    complete(dictionary, encoded).is_err(),
                    "{dictionary:?}: {encoded:?}"
                );
            }
        }
        // Rendering can still recover an absent ASCIIHex terminator.
        assert_eq!(
            super::decode_standalone_stream(b"<< /Filter /ASCIIHexDecode >>", b"4142").unwrap(),
            b"AB"
        );
    }

    #[test]
    fn complete_flate_verifies_checksum_and_predictor_before_returning_bytes() {
        use super::decode_standalone_lossless_filter as complete;
        let plain = vec![b'X'; 128 * 1024];
        let mut output = vec![0; zlib_rs::compress_bound(plain.len())];
        let (encoded, status) =
            zlib_rs::compress_slice(&mut output, &plain, zlib_rs::DeflateConfig::new(6));
        assert_eq!(status, zlib_rs::ReturnCode::Ok);
        let dictionary = b"<< /Filter /FlateDecode >>";
        assert_eq!(complete(dictionary, encoded).unwrap(), plain);
        assert!(complete(dictionary, &encoded[..encoded.len() - 1]).is_err());
        let mut invalid = encoded.to_vec();
        *invalid.last_mut().unwrap() ^= 1;
        assert!(complete(dictionary, &invalid).is_err());
        let mut trailing = encoded.to_vec();
        trailing.push(0);
        assert!(complete(dictionary, &trailing).is_err());
        let predictor = b"<< /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 2 >> >>";
        let mut output = vec![0; 128];
        let (encoded, status) = zlib_rs::compress_slice(
            &mut output,
            &[2, 1, 2, 2, 3, 4],
            zlib_rs::DeflateConfig::new(6),
        );
        assert_eq!(status, zlib_rs::ReturnCode::Ok);
        assert_eq!(complete(predictor, encoded).unwrap(), [1, 2, 4, 6]);
        for raw in [&[2, 1, 2, 2][..], &[5, 1, 2][..]] {
            let (encoded, status) =
                zlib_rs::compress_slice(&mut output, raw, zlib_rs::DeflateConfig::new(6));
            assert_eq!(status, zlib_rs::ReturnCode::Ok);
            assert!(complete(predictor, encoded).is_err());
        }
    }

    #[test]
    fn complete_lossless_filter_rejects_non_scalar_and_invalid_parameters() {
        use super::decode_standalone_lossless_filter as complete;
        for dictionary in [
            b"<< /Filter [/ASCIIHexDecode] >>".as_slice(),
            b"<< /Filter /Unknown >>",
            b"<< /Filter /ASCIIHexDecode /DecodeParms 1 >>",
            b"<< /Filter /ASCIIHexDecode /DecodeParms 8 0 R >>",
            b"<< /Filter /ASCIIHexDecode /F (external) >>",
            b"<< /Filter /ASCIIHexDecode >> invalid",
        ] {
            assert!(complete(dictionary, b"41>").is_err());
        }
    }

    #[test]
    fn standalone_image_accepts_explicit_metadata() {
        let params = super::ImageDecodeParams {
            width: 3,
            height: 1,
            bpc: Some(8),
            num_components: Some(1),
            ..Default::default()
        };
        assert_eq!(
            super::decode_standalone_image_stream(
                b"<< /Filter /ASCIIHexDecode >>",
                b"010203>",
                &params,
            )
            .unwrap(),
            [1, 2, 3],
        );
    }

    #[test]
    fn inline_filter_abbreviation_still_decodes() {
        let mut r = Reader::new(b"<< /F /AHx >>");
        let dict = r
            .read_with_context::<crate::object::Dict<'_>>(&ReaderContext::dummy())
            .unwrap();
        let stream = Stream::new(b"41>", dict);

        assert_eq!(stream.decoded().unwrap().as_ref(), b"A");
    }
}
