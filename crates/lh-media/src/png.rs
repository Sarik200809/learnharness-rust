//! Canonical single-IDAT PNG form for providers.
//! TS: `providerSafePng` (`src/agent/subagents/headless.ts:456-495`).

const SIG_LEN: usize = 8;
const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// Merge a split IDAT stream into one chunk at the first IDAT's
/// position. The zlib stream bytes are identical; only chunk framing
/// (and CRCs) change. Already-canonical or non-PNG input is returned
/// unchanged (headless.ts:458,470).
pub fn provider_safe_png(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() < SIG_LEN + 12 || bytes[0..SIG_LEN] != PNG_SIGNATURE {
        return bytes.to_vec();
    }
    struct Part<'a> {
        kind: &'a [u8],
        data: &'a [u8],
    }
    let mut parts: Vec<Part<'_>> = Vec::new();
    let mut off = SIG_LEN;
    while off + 12 <= bytes.len() {
        let len = read_u32_be(bytes, off) as usize;
        if off + 12 + len > bytes.len() {
            break; // truncated tail — parts gathered so far still apply
        }
        parts.push(Part {
            kind: &bytes[off + 4..off + 8],
            data: &bytes[off + 8..off + 8 + len],
        });
        off += 12 + len;
    }
    let idat_count = parts.iter().filter(|p| p.kind == b"IDAT").count();
    if idat_count < 2 {
        return bytes.to_vec(); // already canonical
    }
    let mut merged: Vec<u8> = Vec::new();
    for p in &parts {
        if p.kind == b"IDAT" {
            merged.extend_from_slice(p.data);
        }
    }
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(&bytes[0..SIG_LEN]);
    let mut emitted_idat = false;
    for p in &parts {
        if p.kind != b"IDAT" {
            out.extend_from_slice(&chunk(p.kind, p.data));
        } else if !emitted_idat {
            out.extend_from_slice(&chunk(b"IDAT", &merged));
            emitted_idat = true;
        }
    }
    out
}

/// One PNG chunk (length + type + data + CRC32).
/// TS: `chunk` (headless.ts:485-492).
fn chunk(kind: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc_input_len = 4 + data.len();
    let crc = crc32(&out[4..4 + crc_input_len]);
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

fn read_u32_be(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// CRC-32 (PNG's polynomial, table-less). TS: `crc32` (headless.ts:495-502).
fn crc32(buf: &[u8]) -> u32 {
    let mut c: u32 = !0;
    for &byte in buf {
        c ^= u32::from(byte);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xedb8_8320
            } else {
                c >> 1
            };
        }
    }
    !c
}
