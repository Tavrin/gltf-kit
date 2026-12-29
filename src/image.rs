//! Image headers: just enough to report dimensions without decoding.

/// Width and height from the header of a PNG, JPEG, WebP, KTX2 or DDS file.
pub fn image_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let le32 = |at: usize| {
        let word = bytes.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(word.try_into().ok()?))
    };
    let be32 = |at: usize| Some(le32(at)?.swap_bytes());
    match crate::sniff_image(bytes)? {
        "image/png" => Some((be32(16)?, be32(20)?)),
        "image/ktx2" => Some((le32(20)?, le32(24)?.max(1))),
        "image/vnd-ms.dds" => Some((le32(16)?, le32(12)?)),
        "image/webp" => {
            let le24 = |at: usize| Some(le32(at)? & 0x00ff_ffff);
            match bytes.get(12..16)? {
                b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
                b"VP8L" => {
                    let bits = le32(21)?;
                    Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
                }
                b"VP8 " => {
                    let bits = le32(26)?;
                    Some((bits & 0x3fff, (bits >> 16) & 0x3fff))
                }
                _ => None,
            }
        }
        "image/jpeg" => {
            let mut at = 2;
            // Far more segments than any real file has before its size.
            for _ in 0..1 << 16 {
                // Segments start with 0xff, possibly repeated as padding.
                if *bytes.get(at)? != 0xff {
                    return None;
                }
                let marker = *bytes.get(at + 1)?;
                match marker {
                    0xff => at += 1,
                    0x01 | 0xd0..=0xd8 => at += 2,
                    0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                        let be16 = |at: usize| {
                            Some(u32::from(*bytes.get(at)?) << 8 | u32::from(*bytes.get(at + 1)?))
                        };
                        return Some((be16(at + 7)?, be16(at + 5)?));
                    }
                    _ => {
                        let high = usize::from(*bytes.get(at + 2)?);
                        let low = usize::from(*bytes.get(at + 3)?);
                        at += 2 + (high << 8 | low).max(2);
                    }
                }
            }
            None
        }
        _ => None,
    }
}
