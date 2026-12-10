//! Literal autolinks over text, as the web finds them: first with micromark's
//! tokenizer, then with `mdast-util-gfm-autolink-literal`'s transform over the
//! text the tokenizer left. Each scan is linear in the text.

use crate::punctuation::is_punctuation;

/// A byte range of the text and the URL it links to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub start: usize,
    pub end: usize,
    pub url: String,
}

/// `brackets` counts the `[` still open before this text in its block, and is
/// moved past it: the tokenizer links nothing inside one.
pub(crate) fn find(text: &str, brackets: &mut usize) -> Vec<Found> {
    let mut found = Vec::new();
    let mut cursor = 0;
    for link in tokenized(text, brackets) {
        transformed(text, cursor, link.start, &mut found);
        cursor = link.end;
        found.push(link);
    }
    transformed(text, cursor, text.len(), &mut found);
    found
}

fn transformed(text: &str, from: usize, to: usize, found: &mut Vec<Found>) {
    let mut cursor = from;
    for link in urls(text, from, to) {
        found.extend(emails(text, cursor, link.start));
        cursor = link.end;
        found.push(link);
    }
    found.extend(emails(text, cursor, to));
}

fn tokenized(text: &str, brackets: &mut usize) -> Vec<Found> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut trails = None;
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let rest = bytes.get(at..).unwrap_or_default();
        let candidate = match byte {
            b'h' | b'H' => [&b"https://"[..], b"http://"]
                .into_iter()
                .find(|p| starts_with_ignore_case(rest, p))
                .map(|p| (at + p.len(), false)),
            b'w' | b'W' if rest.len() > 4 && starts_with_ignore_case(rest, b"www.") => {
                Some((at, true))
            }
            b'[' => {
                *brackets += 1;
                None
            }
            b']' => {
                *brackets = brackets.saturating_sub(1);
                None
            }
            _ => None,
        };
        let Some((domain, www)) = candidate else {
            at += 1;
            continue;
        };
        if *brackets > 0 || !token_may_start(text, at, domain, www) {
            at += 1;
            continue;
        }
        let trails = trails.get_or_insert_with(|| Trails::new(text));
        let (domain_end, underscore) = token_domain(text, domain, trails);
        if let Some(underscore) = underscore {
            // Any other `www.` before it has the same domain end and underscore.
            at = underscore + 1;
            continue;
        }
        let end = token_path(text, domain_end, trails);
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

fn token_may_start(text: &str, at: usize, domain: usize, www: bool) -> bool {
    let previous = previous_char(text, at);
    if www {
        return previous
            .is_none_or(|c| matches!(c, '(' | '*' | '_' | '[' | ']' | '~' | ' ' | '\t' | '\n'));
    }
    let first = text.get(domain..).and_then(|rest| rest.chars().next());
    !previous.is_some_and(|c| c.is_ascii_alphabetic())
        && first.is_some_and(|c| !c.is_ascii_control() && !is_space(c) && !is_punctuation(c))
}

/// The end of the domain, and the last underscore of its last two segments:
/// a domain with one there is refused.
fn token_domain(text: &str, from: usize, trails: &Trails) -> (usize, Option<usize>) {
    let mut last_two = [None, None];
    for (at, c) in text.get(from..).unwrap_or_default().char_indices() {
        let at = from + at;
        match c {
            '.' | '_' if trails.start_at(at) => return (at, last_two[1].or(last_two[0])),
            '_' => last_two[1] = Some(at),
            '.' => last_two = [last_two[1], None],
            '-' => {}
            c if is_space(c) || is_punctuation(c) => return (at, last_two[1].or(last_two[0])),
            _ => {}
        }
    }
    (text.len(), last_two[1].or(last_two[0]))
}

fn token_path(text: &str, from: usize, trails: &Trails) -> usize {
    let mut open = 0;
    let mut close = 0;
    for (at, c) in text.get(from..).unwrap_or_default().char_indices() {
        let at = from + at;
        match c {
            '(' => open += 1,
            ')' if close < open => close += 1,
            '!' | '"' | '&' | '\'' | ')' | '*' | ',' | '.' | ':' | ';' | '<' | '?' | ']' | '_'
            | '~' => {
                if trails.start_at(at) {
                    return at;
                }
                close += usize::from(c == ')');
            }
            c if is_space(c) => return at,
            _ => {}
        }
    }
    text.len()
}

/// Where trailing punctuation runs to the end of a URL.
struct Trails(Vec<bool>);

impl Trails {
    fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut ends = vec![false; bytes.len() + 1];
        let mut after_letters = bytes.len();
        if let Some(last) = ends.last_mut() {
            *last = true;
        }
        for (at, c) in text.char_indices().rev() {
            let next = bytes.get(at + 1).copied();
            let after = |at: usize| ends.get(at).copied().unwrap_or(true);
            let end = match c {
                '!' | '"' | '\'' | ')' | '*' | ',' | '.' | ':' | ';' | '?' | '_' | '~' => {
                    after(at + 1)
                }
                '&' => {
                    next.is_some_and(|b| b.is_ascii_alphabetic())
                        && bytes.get(after_letters) == Some(&b';')
                        && after(after_letters + 1)
                }
                ']' => {
                    let bracket = next.is_none_or(|b| matches!(b, b'(' | b'['));
                    bracket || after(at + 1)
                }
                '<' => true,
                c => is_space(c),
            };
            if !c.is_ascii_alphabetic() {
                after_letters = at;
            }
            if let Some(slot) = ends.get_mut(at) {
                *slot = end;
            }
        }
        Self(ends)
    }

    fn start_at(&self, at: usize) -> bool {
        self.0.get(at).copied().unwrap_or(true)
    }
}

/// JavaScript's `\s`.
fn is_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

fn urls(text: &str, from: usize, to: usize) -> Vec<Found> {
    let bytes = text.as_bytes().get(..to).unwrap_or_default();
    let mut found = Vec::new();
    let mut domain_end = from;
    let mut at = from;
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
        // A `www.` inside a domain already scanned ends where that one does.
        if domain_start >= domain_end {
            domain_end = scan(bytes, domain_start, |b| {
                b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')
            });
        }
        let starts = at == from || boundary_before(text, at);
        if domain_end <= domain_start || !starts {
            at += 1;
            continue;
        }
        let domain = text.get(domain_start..domain_end).unwrap_or_default();
        if let Some(refused) = refused_part(domain) {
            // Any `www.` before the refused part is refused for it too.
            at = (domain_start + refused).max(at + 1);
            continue;
        }
        let end = scan(bytes, domain_end, |b| {
            !matches!(b, b' ' | b'\t' | b'\r' | b'\n')
        });
        let kept = split_trailing(text.get(domain_start..end).unwrap_or_default());
        if kept == 0 {
            // Only trailing punctuation is left before the space.
            at = end;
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
    // The web reads one UTF-16 unit, which no pair's half satisfies.
    previous_char(text, at).is_none_or(|c| c.len_utf16() == 1 && (is_space(c) || is_punctuation(c)))
}

fn email_boundary_before(text: &str, at: usize) -> bool {
    boundary_before(text, at) && previous_char(text, at) != Some('/')
}

/// Where the second to last part of a domain begins, when one of the last two
/// is refused. A domain without a dot always is.
fn refused_part(domain: &str) -> Option<usize> {
    let Some((head, last)) = domain.rsplit_once('.') else {
        return Some(0);
    };
    let start = head.rfind('.').map_or(0, |dot| dot + 1);
    let correct = |part: &str| {
        part.is_empty() || (!part.contains('_') && part.bytes().any(|b| b.is_ascii_alphanumeric()))
    };
    let second = head.get(start..).unwrap_or_default();
    (!correct(last) || !correct(second)).then_some(start)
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
        find(text, &mut 0)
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
            "http://!",
            "http:///",
            "[http://localhost",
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
    fn protocol_urls_follow_the_tokenizer() {
        for (text, shown) in [
            ("https://nodot", "https://nodot"),
            ("at http://localhost:8031.", "http://localhost:8031"),
            ("http://localhost:80/a_b", "http://localhost:80/a_b"),
            ("éhttp://a.b", "http://a.b"),
            ("http://🙂.co", "http://🙂.co"),
            ("1http://a", "http://a"),
            ("http://x.y<z", "http://x.y"),
            ("http://點看/a", "http://點看/a"),
            ("[a] http://localhost", "http://localhost"),
            ("[see http://a.b]", "http://a.b"),
            ("http://a/b&amp;", "http://a/b"),
            ("http://a/b&amp;c", "http://a/b&amp;c"),
            ("http://a/b].", "http://a/b"),
            ("http://a/(b).", "http://a/(b)"),
        ] {
            assert_eq!(links(text), one(shown, shown), "{text}");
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
        for unit in [
            "http://",
            "http://!",
            "http:///",
            "https://(",
            "http://a!",
            "http://a&b",
            "http://a_",
            "www.",
            "_www.",
            "-www.",
            "xwww.",
            "[-www.",
            "_www._",
            "[www.a_b.",
            "a@",
            "a@b.",
            "a.b@c.",
            "https://a.",
            "[https://a",
        ] {
            let text = unit.repeat(200_000 / unit.len());
            let started = phoenix_time::Instant::now();
            let _ = find(&text, &mut 0);
            assert!(started.elapsed().as_secs() < 5, "{unit}");
        }
    }
}
