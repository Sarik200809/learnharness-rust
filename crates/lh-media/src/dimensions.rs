//! Header-only source geometry checks. Never allocate a decoded pixel buffer.
//! TS: `src/agent/tools/learner-image-dimensions.ts`.

/// TS: `MAX_LEARNER_IMAGE_BYTES` (`learner-image-dimensions.ts:2`).
pub const MAX_LEARNER_IMAGE_BYTES: u64 = 25 * 1024 * 1024;
/// TS: `MAX_LEARNER_IMAGE_PIXELS` (`learner-image-dimensions.ts:3`).
pub const MAX_LEARNER_IMAGE_PIXELS: u64 = 16_000_000;
/// TS: `MAX_LEARNER_IMAGE_SIDE` (`learner-image-dimensions.ts:4`).
pub const MAX_LEARNER_IMAGE_SIDE: u64 = 8192;

const INCOMPLETE_HEADER: &str = "Incomplete image header";

fn bounded(width: i64, height: i64) -> Result<(u32, u32), String> {
    if width <= 0 || height <= 0 {
        return Err("Invalid image dimensions".to_string());
    }
    let (w, h) = (width as u64, height as u64);
    if w > MAX_LEARNER_IMAGE_SIDE || h > MAX_LEARNER_IMAGE_SIDE || w * h > MAX_LEARNER_IMAGE_PIXELS
    {
        return Err(
            "Image exceeds 16 megapixels or 8192 pixels per side; provide a smaller image"
                .to_string(),
        );
    }
    Ok((width as u32, height as u32))
}

// Buffer.readUIntXX out-of-bounds throws RangeError in TS, which the
// caller maps to "Incomplete image header" (learner-image-dimensions.ts:89-92).
fn read_u16_le(b: &[u8], at: usize) -> Result<u32, String> {
    let lo = b
        .get(at)
        .copied()
        .ok_or_else(|| INCOMPLETE_HEADER.to_string())?;
    let hi = b
        .get(at + 1)
        .copied()
        .ok_or_else(|| INCOMPLETE_HEADER.to_string())?;
    Ok(u32::from(lo) + (u32::from(hi) << 8))
}

fn read_u16_be(b: &[u8], at: usize) -> Result<u32, String> {
    let hi = b
        .get(at)
        .copied()
        .ok_or_else(|| INCOMPLETE_HEADER.to_string())?;
    let lo = b
        .get(at + 1)
        .copied()
        .ok_or_else(|| INCOMPLETE_HEADER.to_string())?;
    Ok((u32::from(hi) << 8) + u32::from(lo))
}

fn read_u32_le(b: &[u8], at: usize) -> Result<u32, String> {
    let mut v = 0u32;
    for i in 0..4 {
        let byte = b
            .get(at + i)
            .copied()
            .ok_or_else(|| INCOMPLETE_HEADER.to_string())?;
        v += u32::from(byte) << (8 * i);
    }
    Ok(v)
}

fn read_u32_be(b: &[u8], at: usize) -> Result<u32, String> {
    let mut v = 0u32;
    for i in 0..4 {
        let byte = b
            .get(at + i)
            .copied()
            .ok_or_else(|| INCOMPLETE_HEADER.to_string())?;
        v = (v << 8) + u32::from(byte);
    }
    Ok(v)
}

fn read_i32_le(b: &[u8], at: usize) -> Result<i64, String> {
    Ok(i64::from(read_u32_le(b, at)? as i32))
}

fn read_u24_le(b: &[u8], at: usize) -> Result<u32, String> {
    let mut v = 0u32;
    for i in 0..3 {
        let byte = b
            .get(at + i)
            .copied()
            .ok_or_else(|| INCOMPLETE_HEADER.to_string())?;
        v += u32::from(byte) << (8 * i);
    }
    Ok(v)
}

/// TS: `checkImageDimensions` (`learner-image-dimensions.ts:14-93`).
pub fn check_image_dimensions(bytes: &[u8], mime: &str) -> Result<(u32, u32), String> {
    let b = bytes;
    match mime {
        "image/png" => {
            let w = read_u32_be(b, 16)?;
            let h = read_u32_be(b, 20)?;
            return bounded(i64::from(w), i64::from(h));
        }
        "image/bmp" => {
            let dib = read_u32_le(b, 14)?;
            return if dib == 12 {
                bounded(
                    i64::from(read_u16_le(b, 18)?),
                    i64::from(read_u16_le(b, 20)?),
                )
            } else {
                bounded(read_i32_le(b, 18)?, read_i32_le(b, 22)?.abs())
            };
        }
        "image/jpeg" => {
            let mut at = 2usize;
            while at < b.len() {
                let first = b[at];
                at += 1;
                if first != 0xff {
                    break;
                }
                while b.get(at).copied() == Some(0xff) {
                    at += 1;
                }
                // TS reads the marker as possibly-undefined, then
                // readUInt16BE throws RangeError past the end.
                let marker = b
                    .get(at)
                    .copied()
                    .ok_or_else(|| INCOMPLETE_HEADER.to_string())?;
                at += 1;
                if marker == 0xda || marker == 0xd9 {
                    break;
                }
                let length = read_u16_be(b, at)? as usize;
                if length < 2 || at + length > b.len() {
                    break;
                }
                if [
                    0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf,
                ]
                .contains(&marker)
                {
                    if length < 8 {
                        break;
                    }
                    return bounded(
                        i64::from(read_u16_be(b, at + 5)?),
                        i64::from(read_u16_be(b, at + 3)?),
                    );
                }
                at += length;
            }
        }
        "image/gif" => {
            let geometry = bounded(i64::from(read_u16_le(b, 6)?), i64::from(read_u16_le(b, 8)?))?;
            let packed_field = b.get(10).copied().unwrap_or(0);
            let mut at = 13
                + if packed_field & 0x80 != 0 {
                    3 * (1usize << ((packed_field & 7) + 1))
                } else {
                    0
                };
            // skipBlocks (learner-image-dimensions.ts:41-44).
            fn skip_blocks(b: &[u8], at: &mut usize) -> Result<(), String> {
                while *at < b.len() {
                    let n = b[*at] as usize;
                    *at += 1;
                    if n == 0 {
                        return Ok(());
                    }
                    *at += n;
                }
                Err("Incomplete GIF".to_string())
            }
            while at < b.len() {
                let tag = b[at];
                at += 1;
                if tag == 0x3b {
                    return Ok(geometry);
                }
                if tag == 0x21 {
                    at += 1;
                    skip_blocks(b, &mut at)?;
                    continue;
                }
                if tag != 0x2c {
                    break;
                }
                let frame = bounded(
                    i64::from(read_u16_le(b, at + 4)?),
                    i64::from(read_u16_le(b, at + 6)?),
                )?;
                if read_u16_le(b, at)? + frame.0 > geometry.0
                    || read_u16_le(b, at + 2)? + frame.1 > geometry.1
                {
                    break;
                }
                let packed = b.get(at + 8).copied().unwrap_or(0);
                at += 9 + if packed & 0x80 != 0 {
                    3 * (1usize << ((packed & 7) + 1))
                } else {
                    0
                };
                at += 1; // LZW minimum code size
                skip_blocks(b, &mut at)?;
            }
        }
        "image/webp" => {
            let end = read_u32_le(b, 4)? as usize + 8;
            if end > b.len() {
                return Err("Incomplete WebP".to_string());
            }
            fn scan(
                b: &[u8],
                from: usize,
                to: usize,
                frame: bool,
                geometry: &mut Option<(u32, u32)>,
            ) -> Result<(), String> {
                let mut at = from;
                while at + 8 <= to {
                    let kind = std::str::from_utf8(&b[at..at + 4]).unwrap_or("");
                    let size = read_u32_le(b, at + 4)? as usize;
                    let start = at + 8;
                    if start + size > to {
                        return Err("Incomplete WebP chunk".to_string());
                    }
                    if kind == "VP8X" && size >= 10 {
                        *geometry = Some(bounded(
                            1 + i64::from(read_u24_le(b, start + 4)?),
                            1 + i64::from(read_u24_le(b, start + 7)?),
                        )?);
                    }
                    if kind == "VP8 " && size >= 10 {
                        let dimensions = bounded(
                            i64::from(read_u16_le(b, start + 6)? & 0x3fff),
                            i64::from(read_u16_le(b, start + 8)? & 0x3fff),
                        )?;
                        if geometry.is_none() {
                            *geometry = Some(dimensions);
                        }
                    }
                    if kind == "VP8L" && size >= 5 && b[start] == 0x2f {
                        let bits = read_u32_le(b, start + 1)?;
                        let dimensions = bounded(
                            i64::from((bits & 0x3fff) + 1),
                            i64::from(((bits >> 14) & 0x3fff) + 1),
                        )?;
                        if geometry.is_none() {
                            *geometry = Some(dimensions);
                        }
                    }
                    if kind == "ANMF" {
                        if frame || size < 16 {
                            return Err("Invalid WebP animation frame".to_string());
                        }
                        bounded(
                            1 + i64::from(read_u24_le(b, start + 6)?),
                            1 + i64::from(read_u24_le(b, start + 9)?),
                        )?;
                        scan(b, start + 16, start + size, true, geometry)?;
                    }
                    at = start + size + (size % 2);
                }
                Ok(())
            }
            let mut geometry: Option<(u32, u32)> = None;
            scan(b, 12, end, false, &mut geometry)?;
            if let Some(g) = geometry {
                return Ok(g);
            }
        }
        _ => {}
    }
    Err("Could not read valid image dimensions".to_string())
}
