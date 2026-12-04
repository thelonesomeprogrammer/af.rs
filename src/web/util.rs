//! Small HTTP helpers: form decoding (repeated keys kept in order), basic-auth decoding,
//! paging. HTML escaping is done by Maud.

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode one `application/x-www-form-urlencoded` component.
pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Encode a value for use in a URL query.
pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Parse a form body or query string into ordered pairs.
pub fn parse_form(s: &str) -> Vec<(String, String)> {
    s.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (url_decode(k), url_decode(v)),
            None => (url_decode(p), String::new()),
        })
        .collect()
}

/// First value of `key`.
pub fn field<'a>(form: &'a [(String, String)], key: &str) -> Option<&'a str> {
    form.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// Decode standard base64 (padding optional). `None` on invalid input.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let s = s.trim().trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Compare secrets without an early exit.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Does an `Authorization: Basic ...` header carry `password` (any user name)?
pub fn basic_auth_ok(header: Option<&str>, password: &str) -> bool {
    let Some(b64) = header.and_then(|h| {
        let (scheme, rest) = h.trim().split_once(' ')?;
        scheme.eq_ignore_ascii_case("basic").then_some(rest)
    }) else {
        return false;
    };
    let Some(raw) = base64_decode(b64) else {
        return false;
    };
    let pass = match raw.iter().position(|&b| b == b':') {
        Some(i) => &raw[i + 1..],
        None => return false,
    };
    ct_eq(pass, password.as_bytes())
}

/// Host part (with port) of an `Origin` or `Referer` URL.
pub fn url_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some(&rest[..end])
}

/// Entries per page in the paged lists.
pub const PER_PAGE: usize = 10;

/// One page of a list: 1-based `page` of `pages`, and the slice `range` of the full list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub page: usize,
    pub pages: usize,
    pub total: usize,
    pub range: std::ops::Range<usize>,
}

/// Page `requested` (a query value, 1-based) of a list of `total` entries, clamped to the
/// pages that exist. An empty list still has one (empty) page.
pub fn paginate(total: usize, requested: Option<&str>) -> Page {
    let pages = total.div_ceil(PER_PAGE).max(1);
    let page = requested
        .and_then(|p| p.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, pages);
    let start = (page - 1) * PER_PAGE;
    Page {
        page,
        pages,
        total,
        range: start..(start + PER_PAGE).min(total),
    }
}

/// `p` relative to `base` (or whole, when it is not inside).
pub fn rel(p: &std::path::Path, base: &std::path::Path) -> String {
    p.strip_prefix(base).unwrap_or(p).display().to_string()
}

/// The words of a search query, lowercased (empty: no filter).
pub fn search_terms(q: Option<&str>) -> Vec<String> {
    q.unwrap_or_default()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect()
}

/// Does every search word occur (case-insensitively) in at least one of `fields`?
pub fn matches<S: AsRef<str>>(terms: &[String], fields: &[S]) -> bool {
    if terms.is_empty() {
        return true;
    }
    let hay: Vec<String> = fields.iter().map(|f| f.as_ref().to_lowercase()).collect();
    terms
        .iter()
        .all(|t| hay.iter().any(|h| h.contains(t.as_str())))
}

/// "3 min ago" for a Unix timestamp.
pub fn ago(ts: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let d = now.saturating_sub(ts);
    match d {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", d / 60),
        3600..86400 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_forms() {
        assert_eq!(url_decode("a+b%2Fc%"), "a b/c%");
        assert_eq!(url_decode("%C3%A9%4"), "é%4");
        let f = parse_form("k=show&v=The+Office&k=&v=&lookup=on");
        assert_eq!(f.len(), 5);
        assert_eq!(field(&f, "lookup"), Some("on"));
        assert_eq!(url_decode(&url_encode("a b/é?&")), "a b/é?&");
    }

    #[test]
    fn basic_auth() {
        // "user:secret"
        assert!(basic_auth_ok(Some("Basic dXNlcjpzZWNyZXQ="), "secret"));
        assert!(!basic_auth_ok(Some("Basic dXNlcjpzZWNyZXQ="), "secreT"));
        assert!(!basic_auth_ok(Some("Bearer x"), "secret"));
        assert!(!basic_auth_ok(None, "secret"));
        assert_eq!(base64_decode("YWJj").unwrap(), b"abc");
        assert_eq!(base64_decode("YWI=").unwrap(), b"ab");
    }

    #[test]
    fn hosts() {
        assert_eq!(url_host("http://nas:8080/item/1"), Some("nas:8080"));
        assert_eq!(url_host("https://x.example"), Some("x.example"));
        assert_eq!(url_host("nonsense"), None);
    }

    #[test]
    fn search() {
        let t = search_terms(Some("  office  S02 "));
        assert_eq!(t, ["office", "s02"]);
        assert!(matches(&t, &["The Office", "The.Office.S02E01.mkv"]));
        assert!(!matches(&t, &["The Office"]));
        assert!(matches(&search_terms(None), &["anything"]));
        assert!(matches(&search_terms(Some("")), &[] as &[&str]));
    }

    #[test]
    fn pages() {
        let p = paginate(0, None);
        assert_eq!((p.page, p.pages, p.range), (1, 1, 0..0));
        let p = paginate(12, Some("2"));
        assert_eq!((p.page, p.pages, p.range), (2, 2, 10..12));
        assert_eq!(paginate(12, Some("99")).page, 2);
        assert_eq!(paginate(12, Some("0")).page, 1);
        assert_eq!(paginate(12, Some("x")).range, 0..10);
        assert_eq!(paginate(20, Some("2")).pages, 2);
    }
}
