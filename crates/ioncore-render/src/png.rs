//! Minimal PNG (RGB8) encoder using zlib stored blocks. Captures never need
//! compression ratios — only correctness and zero dependencies.

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const CHUNK_TYPE_IHDR: [u8; 4] = *b"IHDR";
const CHUNK_TYPE_IDAT: [u8; 4] = *b"IDAT";
const CHUNK_TYPE_IEND: [u8; 4] = *b"IEND";
const STORED_BLOCK_MAX: usize = 65_535;

fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (index, entry) in table.iter_mut().enumerate() {
            let mut value = index as u32;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    0xEDB8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
            }
            *entry = value;
        }
        table
    });
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc = table[((crc ^ u32::from(*byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let mut crc_input = Vec::with_capacity(4 + payload.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(payload);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for byte in data {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// zlib stream with stored (uncompressed) deflate blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / STORED_BLOCK_MAX * 5 + 16);
    out.push(0x78);
    out.push(0x01);
    let mut chunks = data.chunks(STORED_BLOCK_MAX).peekable();
    if data.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    }
    while let Some(block) = chunks.next() {
        let last = chunks.peek().is_none();
        out.push(u8::from(last));
        let len = block.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// Encodes tightly-packed RGB8 pixels into a PNG image.
pub fn encode_rgb8(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("png: empty image".into());
    }
    let stride = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(3))
        .ok_or("png: too wide")?;
    let Some(expected) = stride.checked_mul(height as usize) else {
        return Err("png: too tall".into());
    };
    if rgb.len() != expected {
        return Err("png: pixel buffer size mismatch".into());
    }
    // Filter type 0 (None) per scanline.
    let mut raw = Vec::with_capacity(rgb.len() + height as usize);
    for row in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&rgb[row * stride..(row + 1) * stride]);
    }
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = Vec::with_capacity(raw.len() * 5 / 4 + 128);
    out.extend_from_slice(&SIGNATURE);
    chunk(&mut out, &CHUNK_TYPE_IHDR, &ihdr);
    chunk(&mut out, &CHUNK_TYPE_IDAT, &zlib_stored(&raw));
    chunk(&mut out, &CHUNK_TYPE_IEND, &[]);
    Ok(out)
}

/// Converts packed BGRA8 (opaque) pixels to RGB8.
pub fn bgra_to_rgb8(bgra: &[u8]) -> Vec<u8> {
    bgra.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses a PNG minimally: signature, IHDR dims, and sums IDAT payloads
    /// back through the stored-block zlib to verify the raw stream.
    #[test]
    fn encodes_round_trippable_stored_zlib() -> Result<(), String> {
        let rgb = vec![200u8; 3 * 2 * 2];
        let png = encode_rgb8(2, 2, &rgb)?;
        assert_eq!(&png[..8], &SIGNATURE);
        // zlib of (1 filter byte + 6 pixel bytes) * 2 rows = 14 bytes raw.
        let raw_len = 2 * (1 + 2 * 3);
        // Find IDAT payload between length and CRC.
        let Some(idat_pos) = png.windows(4).position(|w| w == b"IDAT") else {
            return Err("missing IDAT".into());
        };
        let len = u32::from_be_bytes(
            png[idat_pos - 4..idat_pos]
                .try_into()
                .map_err(|_| "len slice")?,
        ) as usize;
        let payload = &png[idat_pos + 4..idat_pos + 4 + len];
        assert_eq!(payload[0], 0x78);
        let mut data = Vec::new();
        let mut offset = 2;
        loop {
            let header = payload[offset];
            let block_len = u16::from_le_bytes(
                payload[offset + 1..offset + 3]
                    .try_into()
                    .map_err(|_| "block slice")?,
            ) as usize;
            data.extend_from_slice(&payload[offset + 5..offset + 5 + block_len]);
            offset += 5 + block_len;
            if header & 1 == 1 {
                break;
            }
        }
        assert_eq!(data.len(), raw_len);
        assert_eq!(&data[1..7], &[200, 200, 200, 200, 200, 200]);
        Ok(())
    }

    #[test]
    fn rejects_bad_buffers() {
        assert!(encode_rgb8(0, 1, &[]).is_err());
        assert!(encode_rgb8(2, 2, &[0u8; 5]).is_err());
    }

    #[test]
    fn bgra_swizzles_to_rgb() {
        let bgra = [1, 2, 3, 255, 4, 5, 6, 255];
        assert_eq!(bgra_to_rgb8(&bgra), vec![3, 2, 1, 6, 5, 4]);
    }
}
