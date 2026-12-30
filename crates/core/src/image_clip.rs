//! Lossless clipboard image normalization and Windows bitmap representations.

use std::io::{self, Cursor, Write};

use image::codecs::bmp::BmpDecoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits,
    RgbaImage,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::Result;

pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub(crate) const MAX_PIXELS: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_DIMENSION: u32 = 16_384;
const MAX_DIB_BYTES: usize = MAX_PIXELS as usize * 4 + 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
}

/// Validated PNG and a digest of its decoded dimensions and RGBA pixels.
#[derive(Debug, PartialEq, Eq)]
pub struct ClipboardImage {
    png: Vec<u8>,
    dimensions: ImageDimensions,
    hash: [u8; 32],
}

pub(crate) fn thumbnail(png: &[u8], width: u32, height: u32) -> Result<RgbaImage> {
    Ok(DynamicImage::ImageRgba8(decode_png(png)?)
        .thumbnail(width, height)
        .into_rgba8())
}

impl ClipboardImage {
    /// Validates a PNG from transport or local history before handing it to Windows.
    pub fn from_png(png: Vec<u8>) -> Result<Self> {
        let pixels = decode_png(&png)?;
        Ok(Self::new(png, &pixels))
    }

    /// Normalizes a registered clipboard PNG and strips its ancillary metadata.
    pub fn from_clipboard_png(data: &[u8]) -> Result<Self> {
        encode_pixels(decode_png(data)?)
    }

    /// Normalizes a packed CF_DIB or CF_DIBV5 without a BMP file header.
    pub fn from_dib(data: &[u8]) -> Result<Self> {
        if data.len() > MAX_DIB_BYTES {
            return Err(invalid_image("clipboard bitmap exceeds the size limit"));
        }
        let bmp = packed_bitfields_bmp(data);
        let mut decoder = match bmp.as_deref() {
            Some(bmp) => BmpDecoder::new(Cursor::new(bmp)),
            None => BmpDecoder::new_without_file_header(Cursor::new(data)),
        }
        .map_err(io::Error::other)?;
        let (width, height) = decoder.dimensions();
        check_dimensions(width, height)?;
        decoder.set_limits(limits()).map_err(io::Error::other)?;
        encode_pixels(
            DynamicImage::from_decoder(decoder)
                .map_err(io::Error::other)?
                .into_rgba8(),
        )
    }

    fn new(png: Vec<u8>, pixels: &RgbaImage) -> Self {
        let (width, height) = pixels.dimensions();
        let mut hash = Sha256::new();
        hash.update(b"\xffRookieClip image RGBA");
        hash.update(width.to_le_bytes());
        hash.update(height.to_le_bytes());
        hash.update(pixels.as_raw());
        Self {
            png,
            dimensions: ImageDimensions { width, height },
            hash: hash.finalize().into(),
        }
    }

    pub fn png(&self) -> &[u8] {
        &self.png
    }

    pub fn dimensions(&self) -> ImageDimensions {
        self.dimensions
    }

    pub fn hash(&self) -> [u8; 32] {
        self.hash
    }

    /// Produces an alpha-capable DIBV5 and an opaque 24-bit DIB fallback.
    pub fn windows_bitmaps(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        let rgba = decode_png(&self.png)?;
        let (width, height) = rgba.dimensions();
        let mut v5 = bitmap_header(124, width, -(height as i32), 32, 3, rgba.as_raw().len());
        for (offset, mask) in [
            (40, 0x00ff0000_u32),
            (44, 0x0000ff00),
            (48, 0x000000ff),
            (52, 0xff000000),
        ] {
            v5[offset..offset + 4].copy_from_slice(&mask.to_le_bytes());
        }
        v5[56..60].copy_from_slice(&0x73524742_u32.to_le_bytes()); // LCS_sRGB
        v5[108..112].copy_from_slice(&4_u32.to_le_bytes()); // LCS_GM_IMAGES
        v5.reserve_exact(rgba.as_raw().len());
        let row_bytes = width as usize * 3;
        let stride = row_bytes.div_ceil(4) * 4;
        let mut dib = bitmap_header(40, width, height as i32, 24, 0, stride * height as usize);
        dib.reserve_exact(stride * height as usize);
        for pixel in rgba.as_raw().as_chunks::<4>().0 {
            v5.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
        for row in rgba.as_raw().rchunks_exact(width as usize * 4) {
            for pixel in row.as_chunks::<4>().0 {
                dib.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
            }
            dib.resize(dib.len() + stride - row_bytes, 0);
        }
        Ok((v5, dib))
    }
}

fn packed_bitfields_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    let header_size = u32::from_le_bytes(dib.get(..4)?.try_into().ok()?);
    let compression = u32::from_le_bytes(dib.get(16..20)?.try_into().ok()?);
    if !matches!(header_size, 108 | 124) || compression != 3 || dib.len() < header_size as usize {
        return None;
    }
    // image 0.25.10 skips three extra masks in a packed V4/V5 DIB even
    // though those masks are already in the header. Supply the pixel offset.
    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&(14 + header_size).to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

fn bitmap_header(
    size: u32,
    width: u32,
    height: i32,
    depth: u16,
    compression: u32,
    data: usize,
) -> Vec<u8> {
    let mut header = vec![0; size as usize];
    header[..4].copy_from_slice(&size.to_le_bytes());
    header[4..8].copy_from_slice(&width.to_le_bytes());
    header[8..12].copy_from_slice(&height.to_le_bytes());
    header[12..14].copy_from_slice(&1_u16.to_le_bytes());
    header[14..16].copy_from_slice(&depth.to_le_bytes());
    header[16..20].copy_from_slice(&compression.to_le_bytes());
    header[20..24].copy_from_slice(&(data as u32).to_le_bytes());
    header
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_PIXELS * 8);
    limits
}

fn check_dimensions(width: u32, height: u32) -> Result<()> {
    let pixels = u64::from(width) * u64::from(height);
    if width > MAX_DIMENSION || height > MAX_DIMENSION || !(1..=MAX_PIXELS).contains(&pixels) {
        return Err(invalid_image("clipboard image dimensions exceed the limit"));
    }
    Ok(())
}

#[cfg(windows)]
pub fn preview_file(
    data: &[u8],
    width: u32,
    height: u32,
) -> Result<(&'static str, ImageDimensions, RgbaImage)> {
    if data.len() > MAX_IMAGE_BYTES {
        return Err(invalid_image("file preview exceeds 20 MiB"));
    }
    let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let format = match reader.format() {
        Some(ImageFormat::Png) => "PNG",
        Some(ImageFormat::Jpeg) => "JPG",
        Some(ImageFormat::Bmp) => "BMP",
        Some(ImageFormat::Gif) => "GIF",
        Some(ImageFormat::WebP) => "WebP",
        _ => return Err(invalid_image("unsupported file preview")),
    };
    reader.limits(limits());
    let decoder = reader.into_decoder().map_err(io::Error::other)?;
    let (w, h) = decoder.dimensions();
    check_dimensions(w, h)?;
    let image = DynamicImage::from_decoder(decoder).map_err(io::Error::other)?;
    Ok((
        format,
        ImageDimensions {
            width: w,
            height: h,
        },
        image.thumbnail(width, height).into_rgba8(),
    ))
}

fn decode_png(data: &[u8]) -> Result<RgbaImage> {
    if data.len() > MAX_IMAGE_BYTES {
        return Err(invalid_image("clipboard PNG exceeds 20 MiB"));
    }
    let mut reader = ImageReader::with_format(Cursor::new(data), ImageFormat::Png);
    reader.limits(limits());
    let decoder = reader.into_decoder().map_err(io::Error::other)?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    Ok(DynamicImage::from_decoder(decoder)
        .map_err(io::Error::other)?
        .into_rgba8())
}

fn encode_pixels(pixels: RgbaImage) -> Result<ClipboardImage> {
    let mut png = BoundedPng(Vec::new());
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive)
        .write_image(
            pixels.as_raw(),
            pixels.width(),
            pixels.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(io::Error::other)?;
    Ok(ClipboardImage::new(png.0, &pixels))
}

struct BoundedPng(Vec<u8>);

impl Write for BoundedPng {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_IMAGE_BYTES - self.0.len() {
            return Err(io::Error::other("encoded clipboard PNG exceeds 20 MiB"));
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn invalid_image(message: &'static str) -> crate::Error {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

#[cfg(test)]
pub(crate) fn sample_image() -> Result<ClipboardImage> {
    encode_pixels(RgbaImage::from_vec(1, 1, vec![21, 89, 123, 170]).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_bitmaps_preserve_pixel_order_and_dib_v5_alpha() -> Result<()> {
        let pixels = vec![255, 0, 0, 17, 0, 255, 0, 128, 0, 0, 255, 255, 8, 19, 34, 0];
        let image = encode_pixels(RgbaImage::from_vec(2, 2, pixels.clone()).unwrap())?;
        let (v5, dib) = image.windows_bitmaps()?;
        assert_eq!(ClipboardImage::from_dib(&v5)?.hash(), image.hash());
        let mut v4 = v5[..108].to_vec();
        v4[..4].copy_from_slice(&108_u32.to_le_bytes());
        v4.extend_from_slice(&v5[124..]);
        assert_eq!(ClipboardImage::from_dib(&v4)?.hash(), image.hash());
        let opaque = decode_png(ClipboardImage::from_dib(&dib)?.png())?;
        let expected: Vec<u8> = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|color| [color[0], color[1], color[2], 255])
            .collect();
        assert_eq!(opaque.into_raw(), expected);
        assert_eq!(
            ClipboardImage::from_png(image.png().to_vec())?.hash(),
            image.hash()
        );
        assert!(ClipboardImage::from_dib(&dib[..25]).is_err());
        assert!(ClipboardImage::from_png(b"not a PNG".to_vec()).is_err());
        Ok(())
    }
}
