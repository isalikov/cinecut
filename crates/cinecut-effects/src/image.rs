//! Pictures for drawings: PNG and JPEG files, read once when they are given to the library.
//!
//! `resvg` decodes an `<image>` again for every frame it draws. A picture is therefore kept as
//! a PNG whose rows are stored without compression or filtering: decoding that is little more
//! than a copy. It is decoded here exactly as `resvg` decodes the original (8 bits per channel,
//! straight alpha), so the pixels do not change.

use crate::limits;
use std::io::Cursor;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

enum Kind {
    Png,
    Jpeg,
}

fn kind(data: &[u8]) -> Result<Kind, String> {
    if data.starts_with(&PNG_SIGNATURE) {
        Ok(Kind::Png)
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Ok(Kind::Jpeg)
    } else {
        Err("not a PNG or JPEG file; drawings show PNG and JPEG pictures".into())
    }
}

/// Width and height of a PNG or JPEG file, read from its header. Pictures larger than drawings
/// accept are an error here already.
pub fn image_size(data: &[u8]) -> Result<(u32, u32), String> {
    let (w, h) = match kind(data)? {
        Kind::Png => {
            // The first chunk is IHDR: length, type, width, height.
            if data.len() < 24 || &data[12..16] != b"IHDR" {
                return Err("a damaged PNG file: no header".into());
            }
            let be =
                |i: usize| u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
            (be(16), be(20))
        }
        Kind::Jpeg => {
            let mut decoder = JpegDecoder::new_with_options(Cursor::new(data), jpeg_options());
            decoder
                .decode_headers()
                .map_err(|e| format!("a damaged JPEG file: {e}"))?;
            let info = decoder
                .info()
                .ok_or_else(|| "a damaged JPEG file: no header".to_string())?;
            (u32::from(info.width), u32::from(info.height))
        }
    };
    size_ok(w, h)?;
    Ok((w, h))
}

fn size_ok(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err(format!("the picture is {w}x{h} pixels"));
    }
    let px = u64::from(w) * u64::from(h);
    if w > limits::IMAGE_SIDE || h > limits::IMAGE_SIDE || px > limits::IMAGE_PIXELS {
        return Err(format!(
            "the picture is {w}x{h} pixels ({:.1} million); drawings take pictures of at most \
             {:.1} million pixels (4096x4096) and {} pixels a side: scale it down first",
            px as f64 / 1e6,
            limits::IMAGE_PIXELS as f64 / 1e6,
            limits::IMAGE_SIDE
        ));
    }
    Ok(())
}

fn jpeg_options() -> DecoderOptions {
    // As resvg decodes JPEG.
    DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA)
}

/// Decodes a PNG or JPEG file and stores it again for fast decoding: a PNG with stored rows.
pub(crate) fn prepare(data: &[u8]) -> Result<Vec<u8>, String> {
    let (w, h) = image_size(data)?;
    let (px, channels) = match kind(data)? {
        Kind::Png => (decode_png(data)?, 4),
        Kind::Jpeg => (decode_jpeg(data)?, 3),
    };
    Ok(stored_png(w, h, channels, &px))
}

/// Straight RGBA, as `tiny_skia::Pixmap::decode_png` sees the file before it premultiplies.
fn decode_png(data: &[u8]) -> Result<Vec<u8>, String> {
    let bad = |e: png::DecodingError| format!("a damaged or unsupported PNG file: {e}");
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(bad)?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| "the PNG file is too large".to_string())?;
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf).map_err(bad)?;
    buf.truncate(info.buffer_size());
    if info.bit_depth != png::BitDepth::Eight {
        return Err("an unsupported PNG file: not 8 bits per channel after decoding".into());
    }
    let n = info.width as usize * info.height as usize;
    let mut out = Vec::with_capacity(n * 4);
    match info.color_type {
        png::ColorType::Rgba => out = buf,
        png::ColorType::Rgb => {
            for &[r, g, b] in buf.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in &buf {
                out.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for &[g, a] in buf.as_chunks::<2>().0 {
                out.extend_from_slice(&[g, g, g, a]);
            }
        }
        png::ColorType::Indexed => return Err("an unsupported PNG file: indexed colours".into()),
    }
    if out.len() != n * 4 {
        return Err("a damaged PNG file: fewer pixels than its size".into());
    }
    Ok(out)
}

/// RGB, decoded as `resvg` decodes JPEG.
fn decode_jpeg(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = JpegDecoder::new_with_options(Cursor::new(data), jpeg_options());
    decoder
        .decode_headers()
        .map_err(|e| format!("a damaged JPEG file: {e}"))?;
    if let Some(o) = decoder.exif().and_then(|e| orientation(e))
        && o != 1
    {
        return Err(format!(
            "the photo is stored turned (EXIF orientation {o}), and drawings show the pixels as \
             stored: turn the file itself, then use it"
        ));
    }
    if decoder.output_colorspace() != Some(ColorSpace::RGBA) {
        return Err("an unsupported JPEG file: its colours cannot be read as RGB".into());
    }
    let px = decoder
        .decode()
        .map_err(|e| format!("a damaged JPEG file: {e}"))?;
    let rgb: Vec<u8> = px
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, _]| [r, g, b])
        .collect();
    Ok(rgb)
}

/// The orientation tag of EXIF data that starts at its TIFF header.
fn orientation(tiff: &[u8]) -> Option<u16> {
    let little = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |i: usize| -> Option<u16> {
        let b = [*tiff.get(i)?, *tiff.get(i + 1)?];
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |i: usize| -> Option<u32> {
        let b = [
            *tiff.get(i)?,
            *tiff.get(i + 1)?,
            *tiff.get(i + 2)?,
            *tiff.get(i + 3)?,
        ];
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    (0..count.min(512)).find_map(|i| {
        let e = ifd + 2 + 12 * i;
        (u16_at(e)? == 0x0112).then(|| u16_at(e + 8)).flatten()
    })
}

/// An 8-bit PNG (RGB or RGBA, straight alpha) with filter "none" and stored deflate blocks.
fn stored_png(w: u32, h: u32, channels: usize, px: &[u8]) -> Vec<u8> {
    let row = w as usize * channels;
    let mut raw = Vec::with_capacity((row + 1) * h as usize);
    for r in px.chunks_exact(row) {
        raw.push(0);
        raw.extend_from_slice(r);
    }
    let mut z = Vec::with_capacity(raw.len() + raw.len() / 65_535 * 5 + 16);
    z.extend_from_slice(&[0x78, 0x01]);
    let blocks = raw.chunks(65_535).count();
    for (i, block) in raw.chunks(65_535).enumerate() {
        z.push(u8::from(i + 1 == blocks));
        let n = block.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(block);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = Vec::with_capacity(z.len() + 64);
    out.extend_from_slice(&PNG_SIGNATURE);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    // 8 bits, truecolour (2) or truecolour with alpha (6), deflate, no filter choice, no interlace.
    ihdr.extend_from_slice(&[8, if channels == 4 { 6 } else { 2 }, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(crc32(!0, kind), data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

fn crc32(mut crc: u32, data: &[u8]) -> u32 {
    static TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
        let mut t = [0u32; 256];
        for (n, e) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 == 1 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *e = c;
        }
        t
    });
    for &b in data {
        crc = TABLE[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for block in data.chunks(5_552) {
        for &x in block {
            a += u32::from(x);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_of(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        stored_png(w, h, 4, rgba)
    }

    #[test]
    fn a_stored_png_decodes_to_the_same_pixels() {
        let px: Vec<u8> = (0..7 * 5 * 4).map(|i| (i * 37 % 256) as u8).collect();
        let png = png_of(7, 5, &px);
        assert_eq!(image_size(&png).unwrap(), (7, 5));
        let back = prepare(&png).unwrap();
        assert_eq!(decode_png(&back).unwrap(), px);
        // And tiny-skia reads it as resvg will.
        let pm = resvg::tiny_skia::Pixmap::decode_png(&back).unwrap();
        assert_eq!((pm.width(), pm.height()), (7, 5));
    }

    /// How long the renderer takes to decode a full HD picture stored this way, against the same
    /// picture compressed. Run with `--release -- --ignored`.
    #[test]
    #[ignore = "a measurement"]
    fn decode_time_of_a_stored_picture() {
        let (w, h) = (1920u32, 1080u32);
        let px: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i % 251) as u8, (i / w % 256) as u8, 90, 255])
            .collect();
        let stored = png_of(w, h, &px);
        let mut packed = Vec::new();
        let mut enc = png::Encoder::new(&mut packed, w, h);
        enc.set_color(png::ColorType::Rgba);
        let mut wr = enc.write_header().unwrap();
        wr.write_image_data(&px).unwrap();
        wr.finish().unwrap();
        for (name, data) in [("stored", &stored), ("compressed", &packed)] {
            let start = std::time::Instant::now();
            for _ in 0..10 {
                std::hint::black_box(resvg::tiny_skia::Pixmap::decode_png(data).unwrap());
            }
            println!(
                "{name}: {} KiB, {:.2} ms per decode",
                data.len() / 1024,
                start.elapsed().as_secs_f64() * 100.0
            );
        }
    }

    #[test]
    fn crc_and_adler_match_known_values() {
        assert_eq!(!crc32(!0, b"IEND"), 0xAE42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn large_pictures_and_other_files_are_refused() {
        let mut header = png_of(1, 1, &[0, 0, 0, 0]);
        header[16..20].copy_from_slice(&5000u32.to_be_bytes());
        header[20..24].copy_from_slice(&4000u32.to_be_bytes());
        let e = image_size(&header).unwrap_err();
        assert!(e.contains("5000x4000 pixels (20.0 million)"), "{e}");
        assert!(e.contains("4096x4096"), "{e}");
        let e = image_size(b"GIF89a....").unwrap_err();
        assert!(e.contains("not a PNG or JPEG"), "{e}");
    }

    #[test]
    fn exif_orientation_is_read_in_both_byte_orders() {
        // TIFF header, IFD at 8 with one entry: tag 0x0112, SHORT, 1, value 6.
        let mut le = b"II*\0\x08\0\0\0\x01\0".to_vec();
        le.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        assert_eq!(orientation(&le), Some(6));
        let mut be = b"MM\0*\0\0\0\x08\0\x01".to_vec();
        be.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0]);
        assert_eq!(orientation(&be), Some(6));
        assert_eq!(orientation(b"XX"), None);
    }
}
