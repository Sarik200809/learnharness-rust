//! MIME sniffing, header dimensions and EXIF orientation.
//! parity: learnharness/tests/image-processing.test.ts (sniff matrix,
//! EXIF pixel placement), learnharness/tests/learner-image-snapshots.test.ts
//! (dimension caps) — spec 02/04.

use std::io::Cursor;

use image::{DynamicImage, ImageBuffer, Rgba};
use lh_media::{
    apply_orientation, b64_decode, check_image_dimensions, exif_orientation, sniff_file_prefix,
    sniff_mime,
};

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let img = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(
        width,
        height,
        Rgba([0x33, 0xaa, 0xdd, 255]),
    ));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// TS test fixture `bmp()` (image-processing.test.ts:55-69).
fn bmp_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; 62];
    bytes[0..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&62u32.to_le_bytes());
    bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&2i32.to_le_bytes());
    bytes[22..26].copy_from_slice(&1i32.to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
    bytes[34..38].copy_from_slice(&8u32.to_le_bytes());
    bytes[54..60].copy_from_slice(&[0, 0, 255, 0, 255, 0]);
    bytes
}

/// TS test fixture `exifJpeg()` APP1 segment builder
/// (image-processing.test.ts:79-91): returns the full 36-byte segment.
fn exif_app1_segment(orientation: u16) -> Vec<u8> {
    let mut exif = vec![0u8; 36];
    exif[0..4].copy_from_slice(&[0xff, 0xe1, 0, 34]);
    exif[4..10].copy_from_slice(b"Exif\0\0");
    exif[10..12].copy_from_slice(b"II");
    exif[12..14].copy_from_slice(&42u16.to_le_bytes());
    exif[14..18].copy_from_slice(&8u32.to_le_bytes());
    exif[18..20].copy_from_slice(&1u16.to_le_bytes());
    exif[20..22].copy_from_slice(&0x0112u16.to_le_bytes());
    exif[22..24].copy_from_slice(&3u16.to_le_bytes());
    exif[24..28].copy_from_slice(&1u32.to_le_bytes());
    exif[28..30].copy_from_slice(&orientation.to_le_bytes());
    exif
}

fn jpeg_with_exif(orientation: u16) -> Vec<u8> {
    let img = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(12, 8, Rgba([10, 20, 30, 255])));
    let mut jpeg = Vec::new();
    {
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80);
        use image::ImageEncoder as _;
        let rgb = img.to_rgb8();
        encoder
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
    }
    let mut out = jpeg[0..2].to_vec();
    out.extend_from_slice(&exif_app1_segment(orientation));
    out.extend_from_slice(&jpeg[2..]);
    out
}

// parity: image-processing.test.ts:298-327 — sniff matrix.
#[test]
fn mime_sniffing_matches_supported_signatures() {
    assert_eq!(sniff_mime(&png_bytes(2, 2)), Some("image/png"));
    assert_eq!(sniff_mime(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
    assert_eq!(sniff_mime(&[0xff, 0xd8, 0xff, 0xf7]), None);
    assert_eq!(sniff_mime(b"GIF89a"), Some("image/gif"));
    assert_eq!(sniff_mime(b"GIF87a"), Some("image/gif"));
    assert_eq!(sniff_mime(b"RIFFxxxxWEBP"), Some("image/webp"));
    assert_eq!(sniff_mime(b"BM"), None);
    assert_eq!(sniff_mime(b"not an image"), None);
    assert_eq!(
        sniff_mime(&[137, 80, 78, 71, 13, 10, 26, 10]),
        None,
        "truncated PNG signature only"
    );
    assert_eq!(sniff_mime(&bmp_bytes()), Some("image/bmp"));

    let mut bad_bmp = bmp_bytes();
    bad_bmp[26..28].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(sniff_mime(&bad_bmp), None, "planes != 1 rejected");

    // APNG: acTL chunk before IDAT (image-processing.test.ts:310-315).
    let source = png_bytes(2, 2);
    let mut actl = vec![0u8; 20];
    actl[0..4].copy_from_slice(&8u32.to_be_bytes());
    actl[4..8].copy_from_slice(b"acTL");
    let mut apng = source[0..33].to_vec();
    apng.extend_from_slice(&actl);
    apng.extend_from_slice(&source[33..]);
    assert_eq!(sniff_mime(&apng), None);

    // File-prefix sniff reads the first 4100 bytes regardless of name.
    let dir = tempfile::tempdir().unwrap();
    let renamed = dir.path().join("renamed.txt");
    std::fs::write(&renamed, &source).unwrap();
    assert_eq!(sniff_file_prefix(&renamed).unwrap(), Some("image/png"));
    let animated = dir.path().join("animated.png");
    std::fs::write(&animated, &apng).unwrap();
    assert_eq!(sniff_file_prefix(&animated).unwrap(), None);
    assert!(sniff_file_prefix(&dir.path().join("missing")).is_err());
}

// parity: learner-image-snapshots.test.ts:109-143 — header dimension caps.
#[test]
fn dimension_caps_and_header_parsing() {
    let mut header = png_bytes(40, 30);
    header.truncate(32);
    header[16..20].copy_from_slice(&8193u32.to_be_bytes());
    assert!(check_image_dimensions(&header, "image/png")
        .unwrap_err()
        .contains("8192 pixels"));
    header[16..20].copy_from_slice(&5000u32.to_be_bytes());
    header[20..24].copy_from_slice(&4000u32.to_be_bytes());
    assert!(check_image_dimensions(&header, "image/png")
        .unwrap_err()
        .contains("16 megapixels"));
    let err = check_image_dimensions(&[1, 2, 3, 4, 5], "image/png").unwrap_err();
    assert!(err.contains("Incomplete"), "{err}");

    let mut zero = png_bytes(40, 30);
    zero[16..20].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        check_image_dimensions(&zero, "image/png").unwrap_err(),
        "Invalid image dimensions"
    );

    // GIF geometry from the TS snapshot fixture (1×1).
    let gif = b64_decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7").unwrap();
    assert_eq!(check_image_dimensions(&gif, "image/gif"), Ok((1, 1)));

    // BMP dimensions incl. top-down (negative) height.
    assert_eq!(
        check_image_dimensions(&bmp_bytes(), "image/bmp"),
        Ok((2, 1))
    );
    let mut top_down = bmp_bytes();
    top_down[22..26].copy_from_slice(&(-5i32).to_le_bytes());
    assert_eq!(check_image_dimensions(&top_down, "image/bmp"), Ok((2, 5)));

    // JPEG SOF scan.
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08];
    jpeg.extend_from_slice(&10u16.to_be_bytes()); // height
    jpeg.extend_from_slice(&20u16.to_be_bytes()); // width
    jpeg.extend_from_slice(&[1, 1, 1]);
    jpeg.resize(25, 0);
    assert_eq!(check_image_dimensions(&jpeg, "image/jpeg"), Ok((20, 10)));
    assert_eq!(
        check_image_dimensions(&[0xff, 0xd8, 0xff], "image/jpeg").unwrap_err(),
        "Incomplete image header"
    );

    // WebP VP8X canvas.
    let mut webp = vec![0u8; 30];
    webp[0..4].copy_from_slice(b"RIFF");
    webp[4..8].copy_from_slice(&22u32.to_le_bytes());
    webp[8..12].copy_from_slice(b"WEBP");
    webp[12..16].copy_from_slice(b"VP8X");
    webp[16..20].copy_from_slice(&10u32.to_le_bytes());
    webp[24..27].copy_from_slice(&99u32.to_le_bytes()[0..3]); // width 100
    webp[27..30].copy_from_slice(&49u32.to_le_bytes()[0..3]); // height 50
    assert_eq!(check_image_dimensions(&webp, "image/webp"), Ok((100, 50)));

    // WebP VP8L frame larger than the declared 1×1 VP8X canvas
    // (learner-image-snapshots.test.ts:136-143).
    let mut webp = vec![0u8; 44];
    webp[0..4].copy_from_slice(b"RIFF");
    webp[4..8].copy_from_slice(&36u32.to_le_bytes());
    webp[8..12].copy_from_slice(b"WEBP");
    webp[12..16].copy_from_slice(b"VP8X");
    webp[16..20].copy_from_slice(&10u32.to_le_bytes());
    webp[30..34].copy_from_slice(b"VP8L");
    webp[34..38].copy_from_slice(&5u32.to_le_bytes());
    webp[38] = 0x2f;
    webp[39..43].copy_from_slice(&16382u32.to_le_bytes());
    assert!(check_image_dimensions(&webp, "image/webp")
        .unwrap_err()
        .contains("8192 pixels"));

    // Incomplete WebP (RIFF size past the buffer).
    let mut short = webp.clone();
    short[4..8].copy_from_slice(&10_000u32.to_le_bytes());
    assert_eq!(
        check_image_dimensions(&short, "image/webp").unwrap_err(),
        "Incomplete WebP"
    );
}

#[test]
fn exif_orientation_reads_jpeg_and_webp_layouts() {
    for orientation in 1..=8u16 {
        assert_eq!(
            exif_orientation(&jpeg_with_exif(orientation)),
            u32::from(orientation)
        );
    }
    assert_eq!(exif_orientation(&jpeg_with_exif(9)), 1);
    assert_eq!(exif_orientation(&jpeg_with_exif(0)), 1);
    assert_eq!(exif_orientation(&png_bytes(4, 4)), 1);

    // Both WebP EXIF chunk layouts (image-processing.test.ts:256-268),
    // with an odd-size JUNK chunk before EXIF (even-byte padding).
    for orientation in [1u16, 6, 8] {
        let segment = exif_app1_segment(orientation);
        for data in [segment[4..].to_vec(), segment[10..].to_vec()] {
            // segment[4..] starts "Exif\0\0…"; segment[10..] is raw TIFF.
            let mut webp = Vec::new();
            webp.extend_from_slice(b"RIFF");
            webp.extend_from_slice(&0u32.to_le_bytes()); // patched below
            webp.extend_from_slice(b"WEBP");
            webp.extend_from_slice(b"JUNK");
            webp.extend_from_slice(&1u32.to_le_bytes());
            webp.push(b'X');
            webp.push(0); // RIFF pad byte
            webp.extend_from_slice(b"EXIF");
            webp.extend_from_slice(&(data.len() as u32).to_le_bytes());
            webp.extend_from_slice(&data);
            let riff_size = (webp.len() - 8) as u32;
            webp[4..8].copy_from_slice(&riff_size.to_le_bytes());
            assert_eq!(exif_orientation(&webp), u32::from(orientation));
        }
    }
}

// parity: image-processing.test.ts:241-282 — exact pixel placement for
// all eight orientations on a 3×2 source [1 2 3 / 4 5 6].
#[test]
fn apply_orientation_pixel_placement() {
    let expected: [[u32; 6]; 8] = [
        [1, 2, 3, 4, 5, 6],
        [3, 2, 1, 6, 5, 4],
        [6, 5, 4, 3, 2, 1],
        [4, 5, 6, 1, 2, 3],
        [1, 4, 2, 5, 3, 6],
        [4, 1, 5, 2, 6, 3],
        [6, 3, 5, 2, 4, 1],
        [3, 6, 2, 5, 1, 4],
    ];
    for orientation in 1..=8u32 {
        let values = [1u8, 2, 3, 4, 5, 6];
        let mut buf = ImageBuffer::new(3, 2);
        for (i, v) in values.iter().enumerate() {
            buf.put_pixel((i as u32) % 3, (i as u32) / 3, Rgba([*v, 0, 0, 255]));
        }
        let oriented = apply_orientation(DynamicImage::ImageRgba8(buf), orientation);
        let (w, h) = if orientation >= 5 { (2, 3) } else { (3, 2) };
        assert_eq!(
            (oriented.width(), oriented.height()),
            (w, h),
            "orientation {orientation}"
        );
        let got: Vec<u32> = oriented
            .to_rgba8()
            .pixels()
            .map(|p| u32::from(p[0]))
            .collect();
        assert_eq!(
            got.as_slice(),
            &expected[(orientation - 1) as usize],
            "orientation {orientation}"
        );
    }
}
