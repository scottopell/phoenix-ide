use std::fmt;

/// Maximum bytes of peer-supplied text surfaced in local tool output.
pub(crate) const MAX_PEER_TEXT_BYTES: usize = 1024;

/// Text a peer supplied in a response, bounded and labelled for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeerSuppliedText(String);

impl PeerSuppliedText {
    pub(crate) fn from_peer(raw: &str) -> Self {
        let mut text = String::with_capacity(raw.len().min(MAX_PEER_TEXT_BYTES + 3));
        for character in raw.chars() {
            if text.len() + character.len_utf8() > MAX_PEER_TEXT_BYTES {
                text.push('…');
                return Self(text);
            }
            text.push(character);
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
        let long = format!(
            "{}é{}",
            "a".repeat(MAX_PEER_TEXT_BYTES - 1),
            "b".repeat(100)
        );
        let bounded = PeerSuppliedText::from_peer(&long).to_string();
        assert_eq!(
            bounded,
            format!(
                "[peer-supplied text] {}…",
                "a".repeat(MAX_PEER_TEXT_BYTES - 1)
            )
        );
    }
}
