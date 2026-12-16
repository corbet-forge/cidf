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

#[cfg(test)]
mod tests {
    use super::*;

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
