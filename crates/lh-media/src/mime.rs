//! Supported-image MIME sniffing.
//! TS: `src/agent/image-processing/mime.mjs` (ported from Pi 1.1.0
//! `dist/utils/mime.js`, MIT).

use std::io::Read;
use std::path::Path;

/// Bytes read from a file for the magic-byte check.
/// TS: `IMAGE_TYPE_SNIFF_BYTES` (`mime.mjs:3`).
pub const IMAGE_TYPE_SNIFF_BYTES: usize = 4100;

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// Detect a supported image MIME type from magic bytes, or `None`.
/// TS: `detectSupportedImageMimeType` (`mime.mjs:5-22`).
pub fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if starts_with(bytes, &[0xff, 0xd8, 0xff]) {
        return if bytes.get(3).copied() == Some(0xf7) {
            None
        } else {
            Some("image/jpeg")
        };
    }
    if starts_with(bytes, &PNG_SIGNATURE) {
        return if is_png(bytes) && !is_animated_png(bytes) {
            Some("image/png")
        } else {
            None
        };
    }
    if starts_with_ascii(bytes, 0, "GIF87a") || starts_with_ascii(bytes, 0, "GIF89a") {
        return Some("image/gif");
    }
    if starts_with_ascii(bytes, 0, "RIFF") && starts_with_ascii(bytes, 8, "WEBP") {
        return Some("image/webp");
    }
    if starts_with_ascii(bytes, 0, "BM") && is_bmp(bytes) {
        return Some("image/bmp");
    }
    None
}

/// Sniff only the first [`IMAGE_TYPE_SNIFF_BYTES`] of a file.
/// TS: `detectSupportedImageMimeTypeFromFile` (`mime.mjs:23-33`).
pub fn sniff_file_prefix(path: &Path) -> std::io::Result<Option<&'static str>> {
    let mut buf = vec![0u8; IMAGE_TYPE_SNIFF_BYTES];
    let mut file = std::fs::File::open(path)?;
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(sniff_mime(&buf))
}

fn is_png(buffer: &[u8]) -> bool {
    buffer.len() >= 16
        && read_uint32_be(buffer, PNG_SIGNATURE.len()) == 13
        && starts_with_ascii(buffer, 12, "IHDR")
}

fn is_animated_png(buffer: &[u8]) -> bool {
    let mut offset = PNG_SIGNATURE.len();
    while offset + 8 <= buffer.len() {
        let chunk_length = read_uint32_be(buffer, offset) as usize;
        let chunk_type_offset = offset + 4;
        if starts_with_ascii(buffer, chunk_type_offset, "acTL") {
            return true;
        }
        if starts_with_ascii(buffer, chunk_type_offset, "IDAT") {
            return false;
        }
        let next_offset = offset + 8 + chunk_length + 4;
        if next_offset <= offset || next_offset > buffer.len() {
            return false;
        }
        offset = next_offset;
    }
    false
}

fn is_bmp(buffer: &[u8]) -> bool {
    if buffer.len() < 26 {
        return false;
    }
    let declared_file_size = read_uint32_le(buffer, 2) as usize;
    let pixel_data_offset = read_uint32_le(buffer, 10) as usize;
    let dib_header_size = read_uint32_le(buffer, 14) as usize;
    if declared_file_size != 0 && declared_file_size < 26 {
        return false;
    }
    if pixel_data_offset < 14 + dib_header_size {
        return false;
    }
    if declared_file_size != 0 && pixel_data_offset >= declared_file_size {
        return false;
    }
    let (color_planes, bits_per_pixel) = if dib_header_size == 12 {
        (read_uint16_le(buffer, 22), read_uint16_le(buffer, 24))
    } else if (40..=124).contains(&dib_header_size) {
        if buffer.len() < 30 {
            return false;
        }
        (read_uint16_le(buffer, 26), read_uint16_le(buffer, 28))
    } else {
        return false;
    };
    color_planes == 1 && [1, 4, 8, 16, 24, 32].contains(&bits_per_pixel)
}

fn read_uint16_le(buffer: &[u8], offset: usize) -> u32 {
    u32::from(buffer.get(offset).copied().unwrap_or(0))
        + (u32::from(buffer.get(offset + 1).copied().unwrap_or(0)) << 8)
}

fn read_uint32_be(buffer: &[u8], offset: usize) -> u32 {
    u32::from(buffer.get(offset).copied().unwrap_or(0)) * 0x1000000
        + (u32::from(buffer.get(offset + 1).copied().unwrap_or(0)) << 16)
        + (u32::from(buffer.get(offset + 2).copied().unwrap_or(0)) << 8)
        + u32::from(buffer.get(offset + 3).copied().unwrap_or(0))
}

fn read_uint32_le(buffer: &[u8], offset: usize) -> u32 {
    u32::from(buffer.get(offset).copied().unwrap_or(0))
        + (u32::from(buffer.get(offset + 1).copied().unwrap_or(0)) << 8)
        + (u32::from(buffer.get(offset + 2).copied().unwrap_or(0)) << 16)
        + (u32::from(buffer.get(offset + 3).copied().unwrap_or(0)) * 0x1000000)
}

fn starts_with(buffer: &[u8], bytes: &[u8]) -> bool {
    buffer.len() >= bytes.len() && bytes.iter().enumerate().all(|(i, b)| buffer[i] == *b)
}

fn starts_with_ascii(buffer: &[u8], offset: usize, text: &str) -> bool {
    buffer.len() >= offset + text.len()
        && text
            .bytes()
            .enumerate()
            .all(|(i, b)| buffer[offset + i] == b)
}
