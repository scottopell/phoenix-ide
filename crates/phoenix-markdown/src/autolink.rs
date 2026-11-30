//! Literal autolinks over text, as the web's `mdast-util-gfm-autolink-literal`
//! transform finds them. Every scan is a single pass over the text.

/// A byte range of the text and the URL it links to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub start: usize,
    pub end: usize,
    pub url: String,
}

pub(crate) fn find(text: &str) -> Vec<Found> {
    let mut found = urls(text);
    let mut merged = Vec::new();
    let mut cursor = 0;
    for link in found.drain(..) {
        merged.extend(emails(text, cursor, link.start));
        cursor = link.end;
        merged.push(link);
    }
    merged.extend(emails(text, cursor, text.len()));
    merged
}

fn urls(text: &str) -> Vec<Found> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let rest = bytes.get(at..).unwrap_or_default();
        let protocol = [&b"https://"[..], b"http://"]
            .into_iter()
            .find(|p| starts_with_ignore_case(rest, p));
        let www = protocol.is_none() && starts_with_ignore_case(rest, b"www.");
        if protocol.is_none() && !www {
            at += 1;
            continue;
        }
        let domain_start = at + protocol.map_or(0, <[u8]>::len);
        let domain_end = scan(bytes, domain_start, |b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')
        });
        let end = scan(bytes, domain_end, |b| {
            !matches!(b, b' ' | b'\t' | b'\r' | b'\n')
        });
        let domain = text.get(domain_start..domain_end).unwrap_or_default();
        if domain.is_empty() || !boundary_before(text, at) || !is_correct_domain(domain) {
            at = if domain.is_empty() {
                at + 1
            } else {
                end.max(at + 1)
            };
            continue;
        }
        let kept = split_trailing(text.get(domain_start..end).unwrap_or_default());
        if kept == 0 {
            at = end.max(at + 1);
            continue;
        }
        let end = domain_start + kept;
        let shown = text.get(at..end).unwrap_or_default();
        found.push(Found {
            start: at,
            end,
            url: if www {
                format!("http://{shown}")
            } else {
                shown.to_owned()
            },
        });
        at = end;
    }
    found
}

fn emails(text: &str, from: usize, to: usize) -> Vec<Found> {
    let bytes = text.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut found = Vec::new();
    let mut run_start = from;
    let mut at = from;
    while at < to {
        let Some(&byte) = bytes.get(at) else { break };
        if word(byte) || matches!(byte, b'.' | b'+') {
            at += 1;
            continue;
        }
        if byte != b'@' || run_start == at {
            at += 1;
            run_start = at;
            continue;
        }
        let first_end = scan(bytes, at + 1, word).min(to);
        let mut end = first_end;
        let mut dots = 0;
        while first_end > at + 1 && bytes.get(end) == Some(&b'.') && end < to {
            let next = scan(bytes, end + 1, word).min(to);
            if next == end + 1 {
                break;
            }
            dots += 1;
            end = next;
        }
        let last = end.checked_sub(1).and_then(|i| bytes.get(i)).copied();
        let label = scan_back(bytes, end, word);
        // The web links no address whose last label is one character.
        let ends_well = last.is_some_and(|b| b.is_ascii_alphabetic()) && end - label > 1;
        // The match may start at any boundary inside the run; the first is leftmost.
        if dots > 0 && ends_well && email_boundary_before(text, run_start) {
            found.push(Found {
                start: run_start,
                end,
                url: format!("mailto:{}", text.get(run_start..end).unwrap_or_default()),
            });
            at = end;
        } else {
            at += 1;
        }
        run_start = at;
    }
    found
}

fn scan(bytes: &[u8], from: usize, accept: impl Fn(u8) -> bool) -> usize {
    bytes
        .get(from..)
        .and_then(|rest| rest.iter().position(|&b| !accept(b)))
        .map_or(bytes.len(), |offset| from + offset)
}

fn scan_back(bytes: &[u8], end: usize, accept: impl Fn(u8) -> bool) -> usize {
    bytes
        .get(..end)
        .and_then(|head| head.iter().rposition(|&b| !accept(b)))
        .map_or(0, |at| at + 1)
}

fn starts_with_ignore_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn previous_char(text: &str, at: usize) -> Option<char> {
    text.get(..at).and_then(|head| head.chars().next_back())
}

fn boundary_before(text: &str, at: usize) -> bool {
    previous_char(text, at)
        .is_none_or(|c| c.is_whitespace() || (!c.is_alphanumeric() && !c.is_control()))
}

fn email_boundary_before(text: &str, at: usize) -> bool {
    boundary_before(text, at) && previous_char(text, at) != Some('/')
}

fn is_correct_domain(domain: &str) -> bool {
    let mut parts = domain.rsplit('.');
    let last = parts.next();
    let Some(second) = parts.next() else {
        return false;
    };
    [last, Some(second)].into_iter().flatten().all(|part| {
        part.is_empty() || (!part.contains('_') && part.bytes().any(|b| b.is_ascii_alphanumeric()))
    })
}

/// Length of the URL without trailing punctuation, keeping closing parens that
/// balance opening ones.
fn split_trailing(url: &str) -> usize {
    let trail = |b: &u8| b"!\"&'),.:;<>?]}".contains(b);
    let bytes = url.as_bytes();
    let mut end = bytes.len() - bytes.iter().rev().take_while(|b| trail(b)).count();
    let count = |b: u8| bytes.iter().take(end).filter(|&&x| x == b).count();
    let (open, mut close) = (count(b'('), count(b')'));
    let mut at = end;
    while open > close && at < bytes.len() {
        if bytes.get(at) == Some(&b')') {
            close += 1;
            end = at + 1;
        }
        at += 1;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(text: &str) -> Vec<(String, String)> {
        find(text)
            .into_iter()
            .map(|f| (text.get(f.start..f.end).unwrap().to_owned(), f.url))
            .collect()
    }

    fn one(shown: &str, url: &str) -> Vec<(String, String)> {
        vec![(shown.to_owned(), url.to_owned())]
    }

    #[test]
    fn urls_drop_trailing_punctuation_and_balance_parens() {
        assert_eq!(
            links("see https://x.y/z."),
            one("https://x.y/z", "https://x.y/z")
        );
        assert_eq!(
            links("(https://x.y/a(b))"),
            one("https://x.y/a(b)", "https://x.y/a(b)")
        );
        assert_eq!(links("HTTPS://X.Y"), one("HTTPS://X.Y", "HTTPS://X.Y"));
        assert_eq!(links("WWW.x.y"), one("WWW.x.y", "http://WWW.x.y"));
    }

    #[test]
    fn non_links_stay_text() {
        for text in [
            "xhttps://x.y",
            "https://",
            "https://nodot",
            "http://a_b.c_d",
            "wwwx.y",
            "a@b",
            "/a@b.co",
            "a@b.c0",
            "b@c.d",
        ] {
            assert!(links(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn emails_link() {
        assert_eq!(
            links("mail a.b+c@d-e.co now"),
            one("a.b+c@d-e.co", "mailto:a.b+c@d-e.co")
        );
    }

    #[test]
    fn scanning_is_linear() {
        for unit in ["http://", "www.", "a@", "a@b.", "a.b@c.", "https://a."] {
            let text = unit.repeat(200_000 / unit.len());
            let started = std::time::Instant::now();
            let _ = find(&text);
            assert!(started.elapsed().as_secs() < 5, "{unit}");
        }
    }
}
