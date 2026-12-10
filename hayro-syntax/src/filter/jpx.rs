use crate::Limits;
use crate::bit_reader::BitWriter;
use crate::filter::{DecodeMode, FilterResult};
use crate::object::stream::{ImageColorSpace, ImageData, ImageDecodeParams};
use alloc::borrow::Cow;
use alloc::vec;
use alloc::vec::Vec;
use hayro_jpeg2000::{ColorSpace, DecodeSettings};

pub(crate) fn decode(
    data: &[u8],
    params: &ImageDecodeParams,
    limits: Limits,
    mode: DecodeMode,
) -> Option<FilterResult<'static>> {
    let settings = DecodeSettings {
        resolve_palette_indices: false,
        strict: mode == DecodeMode::Complete,
        target_resolution: params.target_dimension,
        cancel: None,
    };

    let image = params
        .num_components
        .filter(|_| !params.is_indexed)
        .and_then(|channels| hayro_jpeg2000::Image::from_codestream(data, channels, &settings).ok())
        .or_else(|| hayro_jpeg2000::Image::new(data, &settings).ok())?;

    let width = image.width();
    let height = image.height();
    if !limits.permits_image(width, height) {
        return None;
    }
    let bpc = if params.is_indexed || mode == DecodeMode::Complete {
        image.original_bit_depth()
    } else {
        8
    };
    let cs = match image.color_space() {
        ColorSpace::Gray => ImageColorSpace::Gray,
        ColorSpace::RGB => ImageColorSpace::Rgb,
        ColorSpace::CMYK => ImageColorSpace::Cmyk,
        ColorSpace::Unknown { num_channels } => ImageColorSpace::Unknown(*num_channels),
        ColorSpace::Icc {
            num_channels: num_components,
            ..
        } => match num_components {
            1 => ImageColorSpace::Gray,
            3 => ImageColorSpace::Rgb,
            4 => ImageColorSpace::Cmyk,
            _ => return None,
        },
    };
    let has_alpha = image.has_alpha();
    let pixels = (width as usize).checked_mul(height as usize)?;
    let color_components = usize::from(cs.num_components());
    let total_channels = color_components.checked_add(usize::from(has_alpha))?;
    if total_channels == 0
        || !limits
            .max_decoded_stream_size
            .permits(pixels.checked_mul(total_channels)?)
    {
        return None;
    }
    if mode == DecodeMode::Complete
        && (!matches!(bpc, 1 | 2 | 4 | 8) || params.bpc.is_some_and(|depth| depth != bpc))
    {
        return None;
    }
    let mut decoder_context = hayro_jpeg2000::DecoderContext::default();
    let decoded = image.decode(&mut decoder_context).ok()?;
    if mode == DecodeMode::Complete
        && (decoded.components().len() != total_channels
            || decoded.components().iter().any(|component| {
                component.bit_depth() != bpc || component.samples().len() != pixels
            }))
    {
        return None;
    }
    let bitmap = decoded.data_u8().ok()?;
    if mode == DecodeMode::Complete && bitmap.len() != pixels.checked_mul(total_channels)? {
        return None;
    }

    let (mut data, mut alpha) = if !has_alpha {
        (bitmap, None)
    } else {
        let mut color_channels =
            Vec::with_capacity((bitmap.len() / total_channels) * color_components);
        let mut alpha_channel = Vec::with_capacity(bitmap.len() / total_channels);

        for sample in bitmap.chunks_exact(total_channels) {
            let (alpha, color) = sample.split_last()?;
            alpha_channel.push(*alpha);
            color_channels.extend_from_slice(color);
        }

        (color_channels, Some(alpha_channel))
    };

    // The decoder always outputs 8 bits.
    if bpc != 8 {
        data = scale(&data, bpc, cs.num_components(), width, height)?;
        // Alpha is a separate single-channel plane, independent of color depth.
        // Leave it at the decoder's 8-bit output in complete mode.
        if mode == DecodeMode::Recover {
            alpha = alpha.and_then(|alpha| scale(&alpha, bpc, 1, width, height));
        }
    }

    Some(FilterResult {
        data: Cow::Owned(data),
        image_data: Some(ImageData {
            alpha,
            color_space: Some(cs),
            bits_per_component: bpc,
            width,
            height,
        }),
    })
}

fn scale(
    data: &[u8],
    bit_per_component: u8,
    num_components: u8,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    if bit_per_component == 0 || bit_per_component > 32 {
        return None;
    }

    let div_factor = ((1 << 8) - 1) as f32;
    let mul_factor = (u32::MAX >> (32 - bit_per_component)) as f32;

    let bits_per_row = (width as usize)
        .checked_mul(num_components as usize)?
        .checked_mul(bit_per_component as usize)?;
    let input_len = bits_per_row.div_ceil(8).checked_mul(height as usize)?;
    let mut input = vec![0; input_len];
    let mut writer = BitWriter::new(&mut input, bit_per_component)?;
    let components_per_row = (num_components as usize).checked_mul(width as usize)?;

    for bytes in data.chunks_exact(components_per_row) {
        for byte in bytes {
            let scaled = ((*byte as f32 / div_factor) * mul_factor + 0.5) as u32;
            writer.write(scaled)?;
        }

        writer.align();
    }

    let final_pos = writer.cur_pos();
    input.truncate(final_pos.div_ceil(8));

    Some(input)
}

#[cfg(test)]
mod tests {
    use crate::object::stream::{ImageDecodeParams, decode_standalone_complete_image_filter};

    #[test]
    fn complete_jpx_retains_color_and_alpha_planes() {
        let data = include_bytes!("../../../hayro-jpeg2000/tests/streams/jp2_rgba.jp2");
        let params = ImageDecodeParams {
            bpc: Some(8),
            num_components: Some(3),
            ..Default::default()
        };
        let decoded =
            decode_standalone_complete_image_filter(b"<< /Filter /JPXDecode >>", data, &params)
                .unwrap();
        let image = decoded.image_data.unwrap();
        let pixels = image.width as usize * image.height as usize;
        assert_eq!(image.bits_per_component, 8);
        assert_eq!(image.color_space.unwrap().num_components(), 3);
        assert_eq!(decoded.data.len(), pixels * 3);
        assert_eq!(image.alpha.unwrap().len(), pixels);
        let wrong_depth = ImageDecodeParams {
            bpc: Some(4),
            ..params
        };
        assert!(
            decode_standalone_complete_image_filter(
                b"<< /Filter /JPXDecode >>",
                data,
                &wrong_depth
            )
            .is_err()
        );
    }
}
