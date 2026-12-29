//! Percent-encoding and data URIs.

/// Whether a URI holds its data itself.
pub(crate) fn is_data_uri(uri: &str) -> bool {
    uri.get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

/// The bytes and media type of a `data:` URI, or `None` if `uri` is not one.
/// A malformed payload is `Some(Err)`.
pub(crate) fn decode_data_uri(uri: &str) -> Option<Result<(String, Vec<u8>), &'static str>> {
    let rest = uri.get(5..).filter(|_| is_data_uri(uri))?;
    let Some((header, payload)) = rest.split_once(',') else {
        return Some(Err("data URI has no payload"));
    };
    let mut parts = header.split(';');
    let mime = parts.next().unwrap_or_default().to_owned();
    let base64 = parts.any(|part| part.eq_ignore_ascii_case("base64"));
    Some(if base64 {
        decode_base64(payload)
            .map(|bytes| (mime, bytes))
            .ok_or("data URI has invalid base64")
    } else {
        percent_decode_bytes(payload)
            .map(|bytes| (mime, bytes))
            .ok_or("data URI has an invalid percent escape")
    })
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut held, mut padding) = (0u32, 0u32, false);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                padding = true;
                continue;
            }
            b'\r' | b'\n' | b' ' => continue,
            _ => return None,
        };
        if padding {
            return None;
        }
        bits = (bits << 6) | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            output.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    // One leftover character cannot encode a byte.
    (held < 6).then_some(output)
}

/// Encodes bytes as a base64 `data:` URI.
pub(crate) fn encode_data_uri(mime: &str, bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = format!("data:{mime};base64,");
    output.reserve(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0u32, |word, (i, byte)| {
            word | u32::from(*byte) << (16 - 8 * i)
        });
        for position in 0..4 {
            if position <= chunk.len() {
                output.push(ALPHABET[(word >> (18 - 6 * position)) as usize & 63] as char);
            } else {
                output.push('=');
            }
        }
    }
    output
}

fn percent_decode_bytes(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            output.push((high * 16 + low) as u8);
        } else {
            output.push(byte);
        }
    }
    Some(output)
}

/// Decodes `%20` and friends into a path; `None` when the result is not UTF-8.
pub(crate) fn percent_decode(text: &str) -> Option<String> {
    String::from_utf8(percent_decode_bytes(text)?).ok()
}

/// The file a relative URI names, in one spelling: `./a%2Epng` and `a.png`
/// are the same file.
pub(crate) fn path_key(uri: &str) -> String {
    let path = percent_decode(uri).unwrap_or_else(|| uri.to_owned());
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// `textures/a.png` as `textures/a-1.png`; also works on URIs.
pub(crate) fn numbered(path: &str, number: usize) -> String {
    let name = path.rfind('/').map_or(0, |slash| slash + 1);
    match path[name..].rfind('.') {
        Some(dot) if dot > 0 => {
            let (stem, extension) = path.split_at(name + dot);
            format!("{stem}-{number}{extension}")
        }
        _ => format!("{path}-{number}"),
    }
}

/// Encodes a relative path as a URI.
pub(crate) fn percent_encode(path: &str) -> String {
    let mut output = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/!$&'()*+,;=@".contains(&byte) {
            output.push(char::from(byte));
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_every_remainder() {
        for length in 0..8u8 {
            let bytes: Vec<u8> = (0..length).map(|i| i.wrapping_mul(77) ^ 0xa5).collect();
            let uri = encode_data_uri("application/octet-stream", &bytes);
            let (mime, decoded) = decode_data_uri(&uri).unwrap().unwrap();
            assert_eq!(mime, "application/octet-stream");
            assert_eq!(decoded, bytes);
        }
    }

    #[test]
    fn malformed_data_uris_are_errors_not_paths() {
        assert!(decode_data_uri("data:text/plain").unwrap().is_err());
        assert!(decode_data_uri("data:;base64,A").unwrap().is_err());
        assert!(decode_data_uri("data:;base64,A*==").unwrap().is_err());
        assert!(decode_data_uri("textures/data.png").is_none());
    }

    #[test]
    fn paths_round_trip() {
        let path = "my textures/été #1.png";
        assert_eq!(percent_decode(&percent_encode(path)).unwrap(), path);
    }

    #[test]
    fn spellings_of_one_path_are_equal() {
        for uri in ["a/b.png", "./a//b.png", "a\\b%2Epng", "x/../a/b.png"] {
            assert_eq!(path_key(uri), "a/b.png");
        }
        assert_eq!(path_key("../../b.png"), "../../b.png");
        assert_eq!(numbered("a.b/c", 1), "a.b/c-1");
        assert_eq!(numbered("a/c.tar.gz", 2), "a/c.tar-2.gz");
    }
}
