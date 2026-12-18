//! Percent-encoding for query values and path segments (RFC 3986 unreserved characters pass).

fn encode_with(s: &str, keep: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || keep.contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A query value or form field.
pub fn encode(s: &str) -> String {
    encode_with(s, &[])
}

/// A path of several segments: the slashes between them stay.
pub fn encode_path(s: &str) -> String {
    encode_with(s, b"/")
}

pub fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `scheme://host[:port]` of an absolute address, the host in lower case and the port written out.
pub fn origin(address: &str) -> Option<String> {
    let (scheme, rest) = address.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?.to_ascii_lowercase();
    if authority.is_empty() {
        return None;
    }
    let has_port = authority
        .rsplit_once(':')
        .is_some_and(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    Some(match (has_port, scheme.as_str()) {
        (true, _) => format!("{scheme}://{authority}"),
        (false, "https") => format!("{scheme}://{authority}:443"),
        (false, "http") => format!("{scheme}://{authority}:80"),
        (false, _) => format!("{scheme}://{authority}"),
    })
}

/// A `Location` (absolute, `//host/...`, `/path` or a relative path) against the address that answered.
pub fn join(base: &str, location: &str) -> Option<String> {
    if location.contains("://") {
        return Some(location.to_owned());
    }
    let (scheme, rest) = base.split_once("://")?;
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let root = format!("{scheme}://{}", &rest[..end]);
    if location.starts_with('/') {
        return Some(format!("{root}{location}"));
    }
    let path = rest[end..].split(['?', '#']).next().unwrap_or("");
    let dir = path.rfind('/').map_or("/", |i| &path[..=i]);
    Some(format!("{root}{dir}{location}"))
}

/// The query of a request target (`/path?a=1&b=2`) as pairs, decoded.
pub fn query_pairs(target: &str) -> Vec<(String, String)> {
    let Some((_, query)) = target.split_once('?') else {
        return Vec::new();
    };
    let query = query.split('#').next().unwrap_or("");
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

fn base64_in(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(alphabet[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

/// Standard base64 with padding (RFC 4648 section 4).
pub fn base64(bytes: &[u8]) -> String {
    base64_in(
        bytes,
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
        true,
    )
}

/// The bytes of a base64 text (RFC 4648 section 4: the standard alphabet, `=` padding). Whitespace is skipped, as the
/// forge's JSON wraps its contents; anything else outside the alphabet is `None`.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0u32);
    let mut padding = 0;
    let mut chars = 0;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                chars += 1;
                continue;
            }
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        if padding > 0 {
            return None;
        }
        chars += 1;
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    // What is left must be the zero bits of the last group, and the padding must complete it.
    if padding > 2 || bits != 0 || chars % 4 != 0 {
        return None;
    }
    Some(out)
}

/// Base64 for addresses, without padding (RFC 4648 section 5).
pub fn base64url(bytes: &[u8]) -> String {
    base64_in(
        bytes,
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
        false,
    )
}

#[cfg(test)]
mod tests {

    #[test]
    fn base64_decodes_what_it_encodes_skips_whitespace_and_refuses_the_rest() {
        for len in 0..40usize {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(
                super::base64_decode(&super::base64(&bytes)),
                Some(bytes),
                "{len}"
            );
        }
        assert_eq!(
            super::base64_decode("aGVs\nbG8=\n"),
            Some(b"hello".to_vec())
        );
        for bad in ["a", "aGVsbG8", "a=bc", "aGVs$G8=", "aGVsbG8=="] {
            assert_eq!(super::base64_decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn origins() {
        assert_eq!(
            origin("https://Forge.Example/a?b").as_deref(),
            Some("https://forge.example:443")
        );
        assert_eq!(
            origin("https://forge.example:443/").as_deref(),
            Some("https://forge.example:443")
        );
        assert_eq!(
            origin("http://127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            origin("http://user@host/x").as_deref(),
            Some("http://host:80")
        );
        assert_eq!(origin("http://[::1]/x").as_deref(), Some("http://[::1]:80"));
        assert_ne!(origin("http://localhost:1/"), origin("http://127.0.0.1:1/"));
        assert_eq!(origin("/relative"), None);
    }

    #[test]
    fn joins() {
        let base = "https://a.example/x/y?q=1";
        assert_eq!(
            join(base, "https://b.example/z").as_deref(),
            Some("https://b.example/z")
        );
        assert_eq!(
            join(base, "//b.example/z").as_deref(),
            Some("https://b.example/z")
        );
        assert_eq!(join(base, "/z?r").as_deref(), Some("https://a.example/z?r"));
        assert_eq!(join(base, "z").as_deref(), Some("https://a.example/x/z"));
        assert_eq!(
            join("https://a.example", "z").as_deref(),
            Some("https://a.example/z")
        );
    }

    use super::*;

    #[test]
    fn base64_matches_the_rfc_vectors() {
        let v = [
            "", "Zg==", "Zm8=", "Zm9v", "Zm9vYg==", "Zm9vYmE=", "Zm9vYmFy",
        ];
        for (n, want) in v.iter().enumerate() {
            assert_eq!(base64(&b"foobar"[..n]), *want);
        }
    }

    #[test]
    fn encoding_round_trips_and_keeps_path_slashes() {
        assert_eq!(encode("a b/c?&="), "a%20b%2Fc%3F%26%3D");
        assert_eq!(encode_path("docs/a b.md"), "docs/a%20b.md");
        assert_eq!(decode("a%20b%2Fc+d%"), "a b/c d%");
        assert_eq!(
            query_pairs("/?code=x%2By&state=s#f"),
            vec![("code".into(), "x+y".into()), ("state".into(), "s".into())]
        );
    }
}
