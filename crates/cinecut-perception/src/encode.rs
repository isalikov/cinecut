//! Image encoders (JPEG via `jpeg-encoder`, PNG via `miniz_oxide` + a small chunk writer)
//! and base64 for MCP image content blocks.

use crate::image::Image;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Png,
}

impl Format {
    pub fn mime(self) -> &'static str {
        match self {
            Format::Jpeg => "image/jpeg",
            Format::Png => "image/png",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Format::Jpeg => "jpg",
            Format::Png => "png",
        }
    }
}

pub fn encode(img: &Image, fmt: Format, quality: u8) -> Result<Vec<u8>, String> {
    match fmt {
        Format::Jpeg => jpeg(img, quality),
        Format::Png => Ok(png(img)),
    }
}

pub fn jpeg(img: &Image, quality: u8) -> Result<Vec<u8>, String> {
    if img.w == 0 || img.h == 0 || img.w > u16::MAX as u32 || img.h > u16::MAX as u32 {
        return Err(format!("cannot encode a {}x{} image as JPEG", img.w, img.h));
    }
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
    enc.encode(
        &img.px,
        img.w as u16,
        img.h as u16,
        jpeg_encoder::ColorType::Rgb,
    )
    .map_err(|e| format!("JPEG encoding failed: {e}"))?;
    Ok(out)
}

/// Lossless 8-bit RGB PNG.
pub fn png(img: &Image) -> Vec<u8> {
    png_raw(img.w, img.h, &img.px, 3)
}

/// Lossless 8-bit RGBA PNG (straight alpha), e.g. rendered text for overlays.
pub fn png_rgba(img: &crate::text::RgbaImage) -> Vec<u8> {
    png_raw(img.w, img.h, &img.px, 4)
}

fn png_raw(w: u32, h: u32, px: &[u8], channels: usize) -> Vec<u8> {
    let row = w as usize * channels;
    let mut raw = Vec::with_capacity((row + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0); // filter: none
        raw.extend_from_slice(&px[y * row..(y + 1) * row]);
    }
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
    let mut out = Vec::with_capacity(z.len() + 64);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    // 8-bit, truecolor (2) or truecolor with alpha (6), deflate, adaptive, no interlace.
    let color_type = if channels == 4 { 6 } else { 2 };
    ihdr.extend_from_slice(&[8, color_type, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32_update(0xFFFF_FFFF, kind);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(crc ^ 0xFFFF_FFFF).to_be_bytes());
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0xFFFF_FFFF, data) ^ 0xFFFF_FFFF
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_png_keeps_alpha() {
        let img = crate::text::RgbaImage {
            w: 2,
            h: 1,
            left: 0,
            top: 0,
            px: vec![255, 0, 0, 255, 0, 0, 255, 64],
        };
        let png = png_rgba(&img);
        assert_eq!(
            &png[..8],
            &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']
        );
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(png[25], 6, "color type: truecolor with alpha");
        // IDAT holds one filter byte per row, then the RGBA bytes unchanged.
        let idat = png.windows(4).position(|w| w == b"IDAT").unwrap();
        let len = u32::from_be_bytes([png[idat - 4], png[idat - 3], png[idat - 2], png[idat - 1]]);
        let raw =
            miniz_oxide::inflate::decompress_to_vec_zlib(&png[idat + 4..idat + 4 + len as usize])
                .unwrap();
        assert_eq!(raw, vec![0, 255, 0, 0, 255, 0, 0, 255, 64]);
    }

    #[test]
    fn crc_and_base64_vectors() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn png_and_jpeg_headers() {
        let img = Image::new(8, 4, [200, 10, 10]);
        let p = png(&img);
        assert_eq!(
            &p[..8],
            &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']
        );
        assert_eq!(&p[12..16], b"IHDR");
        assert_eq!(&p[p.len() - 8..p.len() - 4], b"IEND");
        let j = jpeg(&img, 85).unwrap();
        assert_eq!(&j[..2], &[0xFF, 0xD8]);
        assert_eq!(&j[j.len() - 2..], &[0xFF, 0xD9]);
        assert!(jpeg(&Image::new(0, 0, [0, 0, 0]), 80).is_err());
    }
}
