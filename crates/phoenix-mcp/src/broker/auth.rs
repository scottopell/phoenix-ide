const OWS: [char; 2] = [' ', '\t'];

pub(super) fn has_bearer_scope_error(header: &str) -> bool {
    let mut quoted = false;
    let mut escaped = false;
    let mut bearer = false;
    header
        .split(|c| {
            if escaped {
                escaped = false;
            } else if quoted && c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = !quoted;
            }
            c == ',' && !quoted
        })
        .any(|part| {
            let part = part.trim_matches(OWS);
            if part.is_empty() {
                return false;
            }
            // Only a token followed by '=' continues the preceding challenge.
            if let Some(param) = parameter(part) {
                return bearer && scope_error(param);
            }
            let (scheme, rest) = split_token(part);
            let params = rest.trim_start_matches(OWS);
            let first = if rest.len() == params.len() {
                None
            } else {
                parameter(params)
            };
            bearer = scheme.eq_ignore_ascii_case("Bearer") && first.is_some();
            bearer && first.is_some_and(scope_error)
        })
}

fn split_token(value: &str) -> (&str, &str) {
    let end = value
        .find(|c: char| !c.is_ascii_alphanumeric() && !"!#$%&'*+-.^_`|~".contains(c))
        .unwrap_or(value.len());
    value.split_at(end)
}

fn parameter(part: &str) -> Option<(&str, &str)> {
    let (name, rest) = split_token(part);
    let value = rest
        .trim_start_matches(OWS)
        .strip_prefix('=')?
        .trim_start_matches(OWS);
    let (token, trailing) = split_token(value);
    (!name.is_empty()
        && ((!token.is_empty() && trailing.is_empty()) || quoted_body(value).is_some()))
    .then_some((name, value))
}

fn quoted_body(value: &str) -> Option<&str> {
    let body = value.strip_prefix('"')?.strip_suffix('"')?;
    let mut bytes = body.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'"' => return None,
            b'\\' => {
                bytes.next()?;
            }
            _ => {}
        }
    }
    Some(body)
}

fn scope_error((name, value): (&str, &str)) -> bool {
    if !name.eq_ignore_ascii_case("error") {
        return false;
    }
    if let Some(quoted) = quoted_body(value) {
        let mut bytes = quoted.bytes();
        let decoded = std::iter::from_fn(|| match bytes.next()? {
            b'\\' => Some(bytes.next().unwrap_or(b'\\')),
            byte => Some(byte),
        });
        decoded.eq(b"insufficient_scope".iter().copied())
    } else {
        value == "insufficient_scope"
    }
}
