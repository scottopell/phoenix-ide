//! Typed identifiers for Phoenix's built-in model catalog and for retired
//! built-in identifiers that persisted pins may still name.
//!
//! Internal helpers (defaults, cheap/mid-tier preferences, parallel Work
//! qualification, pricing, legacy replacement) refer to models through these
//! enums so that removing or renaming a built-in is a compile error at every
//! reference instead of a stale string.

macro_rules! model_id_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident { $($variant:ident => $id:literal),+ $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $id),+ }
            }

            /// Parses an exact model identifier.
            #[must_use]
            pub fn from_id(id: &str) -> Option<Self> {
                match id { $($id => Some(Self::$variant),)+ _ => None }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<$name> for str {
            fn eq(&self, other: &$name) -> bool {
                self == other.as_str()
            }
        }

        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                self.as_str() == other.as_str()
            }
        }
    };
}

model_id_enum! {
    /// A model shipped in Phoenix's built-in catalog.
    pub enum BuiltinModelId {
        ClaudeFable52 => "claude-fable-5-2",
        ClaudeOpus55 => "claude-opus-5-5",
        ClaudeSonnet55 => "claude-sonnet-5-5",
        ClaudeHaiku55 => "claude-haiku-5-5",
        GoogleGemini4Neon => "google/gemini-4-neon",
        GoogleGemini4Hydrogen => "google/gemini-4-hydrogen",
        GoogleGemini4Carbon => "google/gemini-4-carbon",
        GoogleGemini4Argon => "google/gemini-4-argon",
        GoogleGemini38Flash => "google/gemini-3.8-flash",
        GoogleGeminiHelium => "google/gemini-helium",
        Gpt63Astra => "gpt-6.3-astra",
        Gpt62Astra => "gpt-6.2-astra",
        Gpt62Sol => "gpt-6.2-sol",
        Gpt61Terra => "gpt-6.1-terra",
        Gpt6Luna => "gpt-6-luna",
        Mock => "mock",
    }
}

model_id_enum! {
    /// A formerly built-in model identifier that persisted conversation or
    /// worker pins may still name.
    pub enum RetiredModelId {
        Gpt53Codex => "gpt-5.3-codex",
        Gpt54 => "gpt-5.4",
        Gpt54Mini => "gpt-5.4-mini",
        Gpt55 => "gpt-5.5",
        Gpt56Sol => "gpt-5.6-sol",
        Gpt56Luna => "gpt-5.6-luna",
        Gpt56Terra => "gpt-5.6-terra",
        Gpt6Astra => "gpt-6-astra",
        Gpt6Sol => "gpt-6-sol",
        Gpt61Sol => "gpt-6.1-sol",
        ClaudeOpus46 => "claude-opus-4-6",
        ClaudeOpus47 => "claude-opus-4-7",
        ClaudeOpus48 => "claude-opus-4-8",
        ClaudeSonnet46 => "claude-sonnet-4-6",
        ClaudeSonnet5 => "claude-sonnet-5",
        ClaudeHaiku45 => "claude-haiku-4-5",
    }
}

impl RetiredModelId {
    /// The built-in model that replaces this retired identifier when its exact
    /// route is unavailable (REQ-LLM legacy model mapping).
    #[must_use]
    pub const fn replacement(self) -> BuiltinModelId {
        match self {
            Self::Gpt53Codex
            | Self::Gpt54
            | Self::Gpt55
            | Self::Gpt56Sol
            | Self::Gpt6Sol
            | Self::Gpt61Sol => BuiltinModelId::Gpt62Sol,
            Self::Gpt54Mini | Self::Gpt56Luna => BuiltinModelId::Gpt6Luna,
            Self::Gpt56Terra => BuiltinModelId::Gpt61Terra,
            Self::Gpt6Astra => BuiltinModelId::Gpt62Astra,
            Self::ClaudeOpus46 | Self::ClaudeOpus47 | Self::ClaudeOpus48 => {
                BuiltinModelId::ClaudeOpus55
            }
            Self::ClaudeSonnet46 | Self::ClaudeSonnet5 => BuiltinModelId::ClaudeSonnet55,
            Self::ClaudeHaiku45 => BuiltinModelId::ClaudeHaiku55,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_round_trip_and_are_unique() {
        for model in BuiltinModelId::ALL {
            assert_eq!(BuiltinModelId::from_id(model.as_str()), Some(*model));
            assert_eq!(RetiredModelId::from_id(model.as_str()), None, "{model}");
        }
        for model in RetiredModelId::ALL {
            assert_eq!(RetiredModelId::from_id(model.as_str()), Some(*model));
            assert_eq!(BuiltinModelId::from_id(model.as_str()), None, "{model}");
        }
        let mut ids: Vec<&str> = BuiltinModelId::ALL
            .iter()
            .map(|m| m.as_str())
            .chain(RetiredModelId::ALL.iter().map(|m| m.as_str()))
            .collect();
        let total = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), total);
    }

    #[test]
    fn retired_replacements_are_explicit() {
        let table: Vec<(&str, &str)> = RetiredModelId::ALL
            .iter()
            .map(|m| (m.as_str(), m.replacement().as_str()))
            .collect();
        assert_eq!(
            table,
            [
                ("gpt-5.3-codex", "gpt-6.2-sol"),
                ("gpt-5.4", "gpt-6.2-sol"),
                ("gpt-5.4-mini", "gpt-6-luna"),
                ("gpt-5.5", "gpt-6.2-sol"),
                ("gpt-5.6-sol", "gpt-6.2-sol"),
                ("gpt-5.6-luna", "gpt-6-luna"),
                ("gpt-5.6-terra", "gpt-6.1-terra"),
                ("gpt-6-astra", "gpt-6.2-astra"),
                ("gpt-6-sol", "gpt-6.2-sol"),
                ("gpt-6.1-sol", "gpt-6.2-sol"),
                ("claude-opus-4-6", "claude-opus-5-5"),
                ("claude-opus-4-7", "claude-opus-5-5"),
                ("claude-opus-4-8", "claude-opus-5-5"),
                ("claude-sonnet-4-6", "claude-sonnet-5-5"),
                ("claude-sonnet-5", "claude-sonnet-5-5"),
                ("claude-haiku-4-5", "claude-haiku-5-5"),
            ]
        );
    }
}
