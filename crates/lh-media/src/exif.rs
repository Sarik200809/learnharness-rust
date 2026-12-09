//! EXIF orientation reading and application.
//! TS: `src/agent/image-processing/exif-orientation.mjs`.

use image::DynamicImage;

/// EXIF orientation (1–8); anything unreadable or out of range reads as 1.
/// TS: `getExifOrientation` (`exif-orientation.mjs:85-106`).
pub fn exif_orientation(bytes: &[u8]) -> u32 {
    let mut tiff_offset: Option<usize> = None;
    if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        tiff_offset = find_jpeg_tiff_offset(bytes);
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        tiff_offset = find_webp_tiff_offset(bytes);
    }
    match tiff_offset {
        Some(off) => read_orientation_from_tiff(bytes, off),
        None => 1,
    }
}

/// Apply an EXIF orientation to a decoded image.
/// TS: `applyExifOrientation` (`exif-orientation.mjs:125-156`): 5 is
/// rotate-90-CW then flip-horizontal, 7 is rotate-90-CCW then
/// flip-horizontal — composed here so pixel placement matches exactly.
pub fn apply_orientation(image: DynamicImage, orientation: u32) -> DynamicImage {
    match orientation {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        5 => image.rotate90().fliph(),
        6 => image.rotate90(),
        7 => image.rotate270().fliph(),
        8 => image.rotate270(),
        _ => image,
    }
}

fn read_orientation_from_tiff(bytes: &[u8], tiff_start: usize) -> u32 {
    if tiff_start + 8 > bytes.len() {
        return 1;
    }
    let byte_order = (u32::from(bytes[tiff_start]) << 8) | u32::from(bytes[tiff_start + 1]);
    let le = byte_order == 0x4949;
    let read16 = |pos: usize| -> u32 {
        if le {
            u32::from(bytes[pos]) | (u32::from(bytes[pos + 1]) << 8)
        } else {
            (u32::from(bytes[pos]) << 8) | u32::from(bytes[pos + 1])
        }
    };
    let read32 = |pos: usize| -> u32 {
        if le {
            u32::from(bytes[pos])
                | (u32::from(bytes[pos + 1]) << 8)
                | (u32::from(bytes[pos + 2]) << 16)
                | (u32::from(bytes[pos + 3]) << 24)
        } else {
            (u32::from(bytes[pos]) << 24)
                | (u32::from(bytes[pos + 1]) << 16)
                | (u32::from(bytes[pos + 2]) << 8)
                | u32::from(bytes[pos + 3])
        }
    };
    let ifd_offset = read32(tiff_start + 4) as usize;
    let ifd_start = tiff_start + ifd_offset;
    if ifd_start + 2 > bytes.len() {
        return 1;
    }
    let entry_count = read16(ifd_start) as usize;
    for i in 0..entry_count {
        let entry_pos = ifd_start + 2 + i * 12;
        if entry_pos + 12 > bytes.len() {
            return 1;
        }
        if read16(entry_pos) == 0x0112 {
            let value = read16(entry_pos + 8);
            return if (1..=8).contains(&value) { value } else { 1 };
        }
    }
    1
}

fn find_jpeg_tiff_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 2usize;
    while offset + 1 < bytes.len() {
        if bytes[offset] != 0xff {
            return None;
        }
        let marker = bytes[offset + 1];
        if marker == 0xff {
            offset += 1;
            continue;
        }
        if marker == 0xe1 {
            if offset + 4 >= bytes.len() {
                return None;
            }
            let segment_start = offset + 4;
            if segment_start + 6 > bytes.len() {
                return None;
            }
            if has_exif_header(bytes, segment_start) {
                return Some(segment_start + 6);
            }
        }
        if offset + 4 > bytes.len() {
            return None;
        }
        let length = (usize::from(bytes[offset + 2]) << 8) | usize::from(bytes[offset + 3]);
        offset += 2 + length;
    }
    None
}

fn find_webp_tiff_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from(bytes[offset + 4])
            | (u32::from(bytes[offset + 5]) << 8)
            | (u32::from(bytes[offset + 6]) << 16)
            | (u32::from(bytes[offset + 7]) << 24);
        let data_start = offset + 8;
        if chunk_id == b"EXIF" {
            if data_start + chunk_size as usize > bytes.len() {
                return None;
            }
            // Some WebP files have "Exif\0\0" prefix before the TIFF header.
            let tiff_start = if chunk_size >= 6 && has_exif_header(bytes, data_start) {
                data_start + 6
            } else {
                data_start
            };
            return Some(tiff_start);
        }
        // RIFF chunks are padded to even size.
        offset = data_start + chunk_size as usize + (chunk_size as usize % 2);
    }
    None
}

fn has_exif_header(bytes: &[u8], offset: usize) -> bool {
    bytes.get(offset..offset + 6) == Some(b"Exif\0\0".as_slice())
}
