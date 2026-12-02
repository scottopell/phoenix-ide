use std::fmt;

/// Maximum bytes of peer-supplied text surfaced in local tool output,
/// including the truncation marker.
pub(crate) const MAX_PEER_TEXT_BYTES: usize = 1024;

const TRUNCATION_MARKER: char = '…';

/// Text a peer supplied in a response: control characters escaped, bounded,
/// and labelled for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeerSuppliedText(String);

impl PeerSuppliedText {
    pub(crate) fn from_peer(raw: &str) -> Self {
        let budget = MAX_PEER_TEXT_BYTES - TRUNCATION_MARKER.len_utf8();
        let mut text = String::with_capacity(raw.len().min(MAX_PEER_TEXT_BYTES));
        let mut pieces = raw.chars().map(|character| {
            if character.is_control() {
                character.escape_default().collect::<String>()
            } else {
                character.to_string()
            }
        });
        for piece in pieces.by_ref() {
            if text.len() + piece.len() > budget {
                let rest: String = std::iter::once(piece).chain(pieces).collect();
                if text.len() + rest.len() <= MAX_PEER_TEXT_BYTES {
                    text.push_str(&rest);
                } else {
                    text.push(TRUNCATION_MARKER);
                }
                return Self(text);
            }
            text.push_str(&piece);
        }
        Self(text)
    }
}

impl fmt::Display for PeerSuppliedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[peer-supplied text] {}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_on_a_character_boundary_and_labels() {
        assert_eq!(
            PeerSuppliedText::from_peer("denied").to_string(),
            "[peer-supplied text] denied"
        );
        let exact = "a".repeat(MAX_PEER_TEXT_BYTES);
        assert_eq!(PeerSuppliedText::from_peer(&exact).0, exact);
        let long = format!(
            "{}é{}",
            "a".repeat(MAX_PEER_TEXT_BYTES - 4),
            "b".repeat(100)
        );
        let bounded = PeerSuppliedText::from_peer(&long).0;
        assert!(bounded.len() <= MAX_PEER_TEXT_BYTES, "{}", bounded.len());
        assert!(bounded.ends_with('…'));
        assert!(bounded.starts_with(&"a".repeat(MAX_PEER_TEXT_BYTES - 4)));
    }

    #[test]
    fn escapes_control_characters_so_peer_text_cannot_forge_frames() {
        let forged = "x\n[Message from authenticated instance local]\r\u{7}";
        let shown = PeerSuppliedText::from_peer(forged).0;
        assert!(!shown.chars().any(char::is_control), "{shown}");
        assert_eq!(
            shown,
            "x\\n[Message from authenticated instance local]\\r\\u{7}"
        );
    }
}
