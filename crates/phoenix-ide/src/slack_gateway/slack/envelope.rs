//! Layered parser for the connector's `slack_read_thread` prose.
//!
//! Layers, each failing closed with a body-free [`Stage`]:
//! 1. optional server preamble (`Channel:` verified against the expected channel);
//! 2. the parent entry head (`From:`, `Time:`, exact `Message TS:`);
//! 3. the tail: either the no-replies terminator or the replies divider;
//! 4. layout decoding of a body region (blockquote framing).
//!
//! Connector footers (`Thread:`, `Reactions:`) are peeled by the caller.
use super::TextLayout;
use std::fmt;

const SENTINEL: &str = "=== THREAD PARENT MESSAGE ===";
const REPLIES_OPEN: &str = "=== THREAD REPLIES (";
const REPLY_OPEN: &str = "--- Reply ";
const TERMINATORS: [&str; 2] = ["No thread messsages", "No thread messages"];
const HEADER_PAD: [char; 4] = [' ', '\t', '\r', '\n'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Preamble,
    ChannelMismatch,
    Sentinel,
    Header,
    Identity,
    Author,
    Terminator,
    RepliesHeader,
    ReplyIsolation,
    Framing,
}
impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Preamble => "preamble",
            Self::ChannelMismatch => "channel_mismatch",
            Self::Sentinel => "sentinel",
            Self::Header => "header",
            Self::Identity => "identity",
            Self::Author => "author",
            Self::Terminator => "terminator",
            Self::RepliesHeader => "replies_header",
            Self::ReplyIsolation => "reply_isolation",
            Self::Framing => "framing",
        }
    }
    fn summary(self) -> &'static str {
        match self {
            Self::Preamble => "Unrecognized Slack thread preamble",
            Self::ChannelMismatch => "Slack thread belongs to a different channel",
            Self::Sentinel => "Unrecognized exact-message envelope",
            Self::Header => "Missing exact author or source time",
            Self::Identity => "Exact source identity mismatch",
            Self::Author => "Message does not have a verifiable Slack author",
            Self::Terminator => "Exact source read did not isolate one message",
            Self::RepliesHeader => "Unrecognized thread replies header",
            Self::ReplyIsolation => "Source is not verified in the claimed root thread",
            Self::Framing => "Unexpected Slack blockquote framing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreambleKind {
    Absent,
    Channel,
    ChannelParticipants,
    Other,
}

/// Structure-only observations of one thread read: never any message text.
#[derive(Debug, Clone, Copy)]
pub(super) struct Shape {
    layout: &'static str,
    preamble: PreambleKind,
    sentinels: usize,
    replies_dividers: usize,
    reply_entries: usize,
    terminator: &'static str,
}
impl Shape {
    fn observe(text: &str, layout: TextLayout) -> Self {
        let mut shape = Self {
            layout: match layout {
                TextLayout::Plain => "plain",
                TextLayout::Blockquoted => "blockquoted",
            },
            preamble: PreambleKind::Absent,
            sentinels: 0,
            replies_dividers: 0,
            reply_entries: 0,
            terminator: "none",
        };
        let mut before_sentinel = true;
        let mut preamble_lines = 0usize;
        for line in text.lines() {
            let trimmed = line.trim_end_matches(HEADER_PAD);
            if trimmed == SENTINEL {
                shape.sentinels += 1;
                before_sentinel = false;
            } else if before_sentinel && !trimmed.is_empty() {
                preamble_lines += 1;
                shape.preamble = match (preamble_lines, trimmed) {
                    (1, l) if l.starts_with("Channel: ") => PreambleKind::Channel,
                    (2, l)
                        if l.starts_with("Participants: ")
                            && shape.preamble == PreambleKind::Channel =>
                    {
                        PreambleKind::ChannelParticipants
                    }
                    _ => PreambleKind::Other,
                };
            }
            shape.replies_dividers += usize::from(line.starts_with(REPLIES_OPEN));
            shape.reply_entries += usize::from(line.starts_with(REPLY_OPEN));
        }
        let end = text.trim_end();
        shape.terminator = if end.ends_with(TERMINATORS[0]) {
            "legacy"
        } else if end.ends_with(TERMINATORS[1]) {
            "corrected"
        } else {
            "none"
        };
        shape
    }
}

/// A rejected envelope. `Display` and [`Self::report`] carry only fixed vocabulary
/// and counts, so they are safe for the database and for logs.
#[derive(Debug, Clone, Copy)]
pub(super) struct EnvelopeError {
    stage: Stage,
    shape: Shape,
}
impl EnvelopeError {
    fn new(stage: Stage, shape: Shape) -> Self {
        Self { stage, shape }
    }
    #[cfg(test)]
    pub(super) fn stage(&self) -> Stage {
        self.stage
    }
    pub(super) fn report(&self, read: &'static str) -> String {
        tracing::warn!(
            read,
            stage = self.stage.name(),
            layout = self.shape.layout,
            preamble = ?self.shape.preamble,
            sentinels = self.shape.sentinels,
            replies_dividers = self.shape.replies_dividers,
            reply_entries = self.shape.reply_entries,
            terminator = self.shape.terminator,
            "Slack thread read did not match the expected connector envelope"
        );
        self.to_string()
    }
}
impl fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.shape;
        write!(
            f,
            "{} [stage={} layout={} preamble={:?} sentinels={} replies_dividers={} reply_entries={} terminator={}]",
            self.stage.summary(),
            self.stage.name(),
            s.layout,
            s.preamble,
            s.sentinels,
            s.replies_dividers,
            s.reply_entries,
            s.terminator
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Replies<'a> {
    /// Replies displayed in this read.
    pub shown: u64,
    /// Replies in the thread as the connector counts them.
    pub total: u64,
    entries: &'a str,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tail<'a> {
    NoReplies,
    Replies(Replies<'a>),
}

#[derive(Debug)]
pub(super) struct Entry<'a> {
    pub author: String,
    body: &'a str,
    layout: TextLayout,
    shape: Shape,
}
impl Entry<'_> {
    /// Decodes the body region; a blockquoted body admits no column-0 line.
    pub(super) fn decoded_body(&self) -> Result<String, EnvelopeError> {
        self.layout
            .decode(self.body.trim_end())
            .map_err(|_| EnvelopeError::new(Stage::Framing, self.shape))
    }
}

#[derive(Debug)]
pub(super) struct Parent<'a> {
    pub entry: Entry<'a>,
    pub tail: Tail<'a>,
}
impl Parent<'_> {
    pub(super) fn isolated(&self) -> Result<(), EnvelopeError> {
        match self.tail {
            Tail::NoReplies => Ok(()),
            Tail::Replies(_) => Err(EnvelopeError::new(Stage::Terminator, self.entry.shape)),
        }
    }
    /// The single reply a parent-scoped read must contain, exactly matching `ts`.
    pub(super) fn sole_reply(&self, ts: &str) -> Result<Entry<'_>, EnvelopeError> {
        let shape = self.entry.shape;
        let fail = |stage| EnvelopeError::new(stage, shape);
        let Tail::Replies(replies) = self.tail else {
            return Err(fail(Stage::ReplyIsolation));
        };
        if replies.shown != 1 {
            return Err(fail(Stage::ReplyIsolation));
        }
        let after = replies
            .entries
            .strip_prefix("--- Reply 1 of 1 ---")
            .map(|rest| rest.trim_start_matches([' ', '\t', '\r']))
            .and_then(|rest| rest.strip_prefix('\n'))
            .ok_or_else(|| fail(Stage::ReplyIsolation))?;
        let (author, body) = entry_head(after, ts).map_err(fail)?;
        if body
            .lines()
            .any(|line| line.starts_with(REPLY_OPEN) || line.starts_with("=== THREAD "))
        {
            return Err(fail(Stage::ReplyIsolation));
        }
        Ok(Entry {
            author,
            body,
            layout: self.entry.layout,
            shape,
        })
    }
}

pub(super) fn parse_parent<'a>(
    text: &'a str,
    layout: TextLayout,
    channel: &str,
    ts: &str,
) -> Result<Parent<'a>, EnvelopeError> {
    let shape = Shape::observe(text, layout);
    let fail = |stage| EnvelopeError::new(stage, shape);
    let after_sentinel = split_preamble(text, channel).map_err(fail)?;
    let (author, rest) = entry_head(after_sentinel, ts).map_err(fail)?;
    let (body, tail) = split_tail(rest).map_err(fail)?;
    Ok(Parent {
        entry: Entry {
            author,
            body,
            layout,
            shape,
        },
        tail,
    })
}

fn split_preamble<'a>(text: &'a str, channel: &str) -> Result<&'a str, Stage> {
    let (mut channel_seen, mut participants_seen) = (false, false);
    let mut rest = text;
    while !rest.is_empty() {
        let (line, tail) = rest.split_once('\n').unwrap_or((rest, ""));
        let line = line.trim_end_matches(HEADER_PAD);
        if line == SENTINEL {
            return Ok(tail);
        }
        rest = tail;
        if line.is_empty() {
            continue;
        }
        if let Some(value) = line.strip_prefix("Channel: ") {
            if channel_seen || participants_seen {
                return Err(Stage::Preamble);
            }
            channel_seen = true;
            if channel_id(value).ok_or(Stage::Preamble)? != channel {
                return Err(Stage::ChannelMismatch);
            }
        } else if line.starts_with("Participants: ") && channel_seen && !participants_seen {
            participants_seen = true;
        } else if !text
            .lines()
            .any(|l| l.trim_end_matches(HEADER_PAD) == SENTINEL)
        {
            return Err(Stage::Sentinel);
        } else {
            return Err(Stage::Preamble);
        }
    }
    Err(Stage::Sentinel)
}

/// The channel ID in `<name> (<ID>)`; names may themselves contain parentheses.
fn channel_id(value: &str) -> Option<&str> {
    let (_, id) = value.strip_suffix(')')?.rsplit_once('(')?;
    let mut chars = id.chars();
    let kind = chars.next()?;
    let rest = chars.as_str();
    (matches!(kind, 'C' | 'D' | 'G')
        && !rest.is_empty()
        && rest
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
    .then_some(id)
}

fn entry_head<'a>(text: &'a str, ts: &str) -> Result<(String, &'a str), Stage> {
    let mut lines = text.splitn(4, '\n');
    let mut header = || lines.next().map(|line| line.trim_end_matches(HEADER_PAD));
    let from = header()
        .and_then(|line| line.strip_prefix("From: "))
        .ok_or(Stage::Header)?;
    header()
        .filter(|line| line.starts_with("Time: "))
        .ok_or(Stage::Header)?;
    if header() != Some(format!("Message TS: {ts}").as_str()) {
        return Err(Stage::Identity);
    }
    let author = from
        .rsplit('(')
        .next()
        .and_then(|s| s.strip_suffix(')'))
        .filter(|s| {
            (s.starts_with('U') || s.starts_with('W') || s.starts_with('B'))
                && s.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .ok_or(Stage::Author)?;
    Ok((author.into(), lines.next().unwrap_or("")))
}

/// A read that ends with the no-replies footer is a no-replies read, whatever
/// divider-shaped text its body contains; only then are dividers structural.
fn split_tail(rest: &str) -> Result<(&str, Tail<'_>), Stage> {
    let end = rest.trim_end();
    for terminator in TERMINATORS {
        if let Some(body) = end
            .strip_suffix(terminator)
            .filter(|body| body.is_empty() || body.ends_with('\n'))
        {
            return Ok((body, Tail::NoReplies));
        }
    }
    if let Some(after) = rest.strip_prefix(REPLIES_OPEN) {
        return Ok(("", Tail::Replies(parse_replies(after)?)));
    }
    if let Some((body, after)) = rest.split_once(&format!("\n{REPLIES_OPEN}")) {
        return Ok((body, Tail::Replies(parse_replies(after)?)));
    }
    Err(Stage::Terminator)
}

/// `after_open` follows the `=== THREAD REPLIES (` prefix of the divider line.
fn parse_replies(after_open: &str) -> Result<Replies<'_>, Stage> {
    let (line, rest) = after_open.split_once('\n').unwrap_or((after_open, ""));
    let inner = line
        .trim_end_matches(HEADER_PAD)
        .strip_suffix(") ===")
        .ok_or(Stage::RepliesHeader)?;
    let count = |digits: &str| digits.parse::<u64>().ok();
    let (shown, total) = if let Some(total) = inner.strip_suffix(" total") {
        let total = count(total).ok_or(Stage::RepliesHeader)?;
        (total, total)
    } else {
        let (shown, rest) = inner.split_once(" of ").ok_or(Stage::RepliesHeader)?;
        let (total, word) = rest.split_once(' ').ok_or(Stage::RepliesHeader)?;
        if !matches!(word, "reply" | "replies") {
            return Err(Stage::RepliesHeader);
        }
        (
            count(shown).ok_or(Stage::RepliesHeader)?,
            count(total).ok_or(Stage::RepliesHeader)?,
        )
    };
    let entries = rest.trim_start();
    if !entries.starts_with(REPLY_OPEN) {
        return Err(Stage::RepliesHeader);
    }
    Ok(Replies {
        shown,
        total,
        entries,
    })
}

/// `Thread: <N> reply|replies (latest: <text>)`, the connector's parent summary line.
pub(super) fn thread_summary_count(line: &str) -> Option<u64> {
    let rest = line.trim_end_matches(HEADER_PAD).strip_prefix("Thread: ")?;
    let (count, rest) = rest.split_once(' ')?;
    let (word, rest) = rest.split_once(' ')?;
    let latest = rest.strip_prefix("(latest: ")?.strip_suffix(')')?;
    (matches!(word, "reply" | "replies")
        && !latest.trim().is_empty()
        && !count.is_empty()
        && count.chars().all(|c| c.is_ascii_digit()))
    .then(|| count.parse().ok().filter(|n| *n > 0))
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: &str = "1234567890.123456";
    const CHANNEL: &str = "CEXAMPLE1";

    fn parent(layout_prefix: &str, body: &str, tail: &str) -> String {
        format!(
            "{layout_prefix}=== THREAD PARENT MESSAGE ===\nFrom: Example User <user@example.com> (UOWNER)\nTime: fixture\nMessage TS: {TS}\n{body}{tail}"
        )
    }
    fn stage(text: &str, layout: TextLayout) -> Stage {
        parse_parent(text, layout, CHANNEL, TS).unwrap_err().stage()
    }

    #[test]
    fn preamble_is_optional_and_verified_against_the_expected_channel() {
        for prefix in [
            "",
            "Channel: #example-channel (CEXAMPLE1)\n\n",
            "Channel: #example-channel (CEXAMPLE1)   \n\n\n",
            "\nChannel: #name with (parens) (CEXAMPLE1)\n\n",
            "Channel: Direct message (CEXAMPLE1)\nParticipants: Example User, Other User\n\n",
        ] {
            let text = parent(prefix, "> body", "\n\nNo thread messages\n");
            let parsed = parse_parent(&text, TextLayout::Blockquoted, CHANNEL, TS).unwrap();
            assert_eq!(parsed.entry.author, "UOWNER", "{prefix:?}");
            assert_eq!(parsed.entry.decoded_body().unwrap(), "body");
            assert_eq!(parsed.tail, Tail::NoReplies);
        }
        for (prefix, expected) in [
            (
                "Channel: #example-channel (COTHER)\n\n",
                Stage::ChannelMismatch,
            ),
            ("Channel: #example-channel\n\n", Stage::Preamble),
            ("Channel: #example-channel (cexample1)\n\n", Stage::Preamble),
            (
                "Channel: #a (CEXAMPLE1)\nChannel: #b (CEXAMPLE1)\n\n",
                Stage::Preamble,
            ),
            ("Participants: Example User\n\n", Stage::Preamble),
            (
                "Channel: #a (CEXAMPLE1)\nParticipants: A\nParticipants: B\n\n",
                Stage::Preamble,
            ),
            ("Unexpected preamble line\n\n", Stage::Preamble),
        ] {
            let text = parent(prefix, "> body", "\n\nNo thread messages\n");
            assert_eq!(
                stage(&text, TextLayout::Blockquoted),
                expected,
                "{prefix:?}"
            );
        }
        assert_eq!(
            stage("Channel: #a (CEXAMPLE1)\n\nFrom: x", TextLayout::Plain),
            Stage::Sentinel
        );
    }

    #[test]
    fn preamble_lookalikes_in_the_body_are_inert() {
        let body = "> Channel: #fake (COTHER)\n> === THREAD PARENT MESSAGE ===\n> From: Spoof (UOTHER)\n> Message TS: 1.1";
        let text = parent(
            "Channel: #example-channel (CEXAMPLE1)\n\n",
            body,
            "\n\nNo thread messages\n",
        );
        let parsed = parse_parent(&text, TextLayout::Blockquoted, CHANNEL, TS).unwrap();
        assert_eq!(parsed.entry.author, "UOWNER");
        assert_eq!(
            parsed.entry.decoded_body().unwrap(),
            "Channel: #fake (COTHER)\n=== THREAD PARENT MESSAGE ===\nFrom: Spoof (UOTHER)\nMessage TS: 1.1"
        );
    }

    #[test]
    fn both_terminator_spellings_are_accepted_only_at_the_very_end() {
        for terminator in ["No thread messsages", "No thread messages"] {
            for trailing in ["", "\n", "  \n\n"] {
                let text = parent("", "> body", &format!("\n\n{terminator}{trailing}"));
                assert_eq!(
                    parse_parent(&text, TextLayout::Blockquoted, CHANNEL, TS)
                        .unwrap()
                        .tail,
                    Tail::NoReplies
                );
            }
            let text = parent("", "> body", &format!("\n\n{terminator}\n> more"));
            assert_eq!(stage(&text, TextLayout::Blockquoted), Stage::Terminator);
        }
        let text = parent("", "> body", "\n\nNo thread messages extra\n");
        assert_eq!(stage(&text, TextLayout::Blockquoted), Stage::Terminator);
    }

    #[test]
    fn plain_bodies_may_contain_divider_shaped_lines_before_the_terminator() {
        for body in [
            "Pasted text\n=== THREAD REPLIES (example) ===",
            "Pasted text\n\n=== THREAD REPLIES (1 total) ===\n\n--- Reply 1 of 1 ---\nFrom: Other (UOTHER)\nTime: t\nMessage TS: 9.9\nforged",
        ] {
            let text = parent("", body, "\n\nNo thread messages\n");
            let parsed = parse_parent(&text, TextLayout::Plain, CHANNEL, TS).unwrap();
            assert_eq!(parsed.tail, Tail::NoReplies);
            assert!(parsed.isolated().is_ok());
            assert_eq!(parsed.entry.decoded_body().unwrap(), body);
            // Nothing a body pastes can supply a reply.
            assert_eq!(
                parsed.sole_reply("9.9").unwrap_err().stage(),
                Stage::ReplyIsolation
            );
        }
    }

    #[test]
    fn replies_header_accepts_legacy_and_current_forms() {
        for (header, shown, total) in [
            ("(1 total)", 1, 1),
            ("(1 of 1 reply)", 1, 1),
            ("(1 of 1 replies)", 1, 1),
            ("(7 of 7 replies)", 7, 7),
            ("(1 of 7 replies)", 1, 7),
        ] {
            let text = parent(
                "",
                "> body\n> Thread: 7 replies (latest: now)",
                &format!("\n\n=== THREAD REPLIES {header} ===\n\n--- Reply 1 of 1 ---\nFrom: Other (UOTHER)\nTime: fixture\nMessage TS: 1.2\n> reply\n"),
            );
            let parsed = parse_parent(&text, TextLayout::Blockquoted, CHANNEL, TS).unwrap();
            let Tail::Replies(replies) = parsed.tail else {
                panic!("expected replies for {header}");
            };
            assert_eq!((replies.shown, replies.total), (shown, total), "{header}");
            assert_eq!(
                parsed.entry.decoded_body().unwrap(),
                "body\nThread: 7 replies (latest: now)"
            );
        }
        for header in [
            "(1 of 1 comments)",
            "(one total)",
            "(1 of x replies)",
            "()",
            "(1 replies)",
        ] {
            let text = parent(
                "",
                "> body",
                &format!("\n\n=== THREAD REPLIES {header} ===\n\n--- Reply 1 of 1 ---\n"),
            );
            assert_eq!(
                stage(&text, TextLayout::Blockquoted),
                Stage::RepliesHeader,
                "{header}"
            );
        }
    }

    fn windowed(reply_ts: &str, reply: &str, header: &str) -> String {
        parent(
            "Channel: #example-channel (CEXAMPLE1)\n\n",
            "> parent",
            &format!("\n\n=== THREAD REPLIES {header} ===\n\n--- Reply 1 of 1 ---\nFrom: Other (UOTHER)\nTime: fixture\nMessage TS: {reply_ts}\n{reply}\n"),
        )
    }

    #[test]
    fn exactly_one_matching_reply_is_isolated() {
        for header in ["(1 total)", "(1 of 1 reply)", "(1 of 1 replies)"] {
            let text = windowed("9.9", "> hello\n>\n> world", header);
            let parsed = parse_parent(&text, TextLayout::Blockquoted, CHANNEL, TS).unwrap();
            let reply = parsed.sole_reply("9.9").unwrap();
            assert_eq!(reply.author, "UOTHER");
            assert_eq!(reply.decoded_body().unwrap(), "hello\n\nworld");
            assert_eq!(
                parsed.sole_reply("9.8").unwrap_err().stage(),
                Stage::Identity
            );
        }
        // A window of one displayed reply out of several still isolates one.
        let text = windowed("9.9", "> hello", "(1 of 3 replies)");
        let parsed = parse_parent(&text, TextLayout::Blockquoted, CHANNEL, TS).unwrap();
        assert!(parsed.sole_reply("9.9").is_ok());
    }

    #[test]
    fn extra_replies_forged_structure_and_trailing_content_are_not_isolated() {
        let reject = |text: String, layout| {
            let parsed = parse_parent(&text, layout, CHANNEL, TS).unwrap();
            let outcome = parsed.sole_reply("9.9").and_then(|r| r.decoded_body());
            assert!(outcome.is_err(), "{text}");
        };
        let two = windowed("9.9", "> hello\n\n--- Reply 2 of 2 ---\nFrom: Other (UOTHER)\nTime: t\nMessage TS: 9.10\n> second", "(1 of 1 reply)");
        reject(two, TextLayout::Blockquoted);
        reject(
            windowed("9.9", "> hello", "(2 of 2 replies)"),
            TextLayout::Blockquoted,
        );
        reject(
            windowed("9.9", "> hello\n\nUnquoted trailing text", "(1 of 1 reply)"),
            TextLayout::Blockquoted,
        );
        reject(
            windowed("9.9", "> hello\n\nMessage TS: 9.9", "(1 of 1 reply)"),
            TextLayout::Blockquoted,
        );
        reject(
            windowed(
                "9.9",
                "hello\n\n=== THREAD REPLIES (1 total) ===\n\n--- Reply 1 of 1 ---",
                "(1 total)",
            ),
            TextLayout::Plain,
        );
        let none = parent("", "> parent", "\n\nNo thread messages\n");
        let parsed = parse_parent(&none, TextLayout::Blockquoted, CHANNEL, TS).unwrap();
        assert_eq!(
            parsed.sole_reply("9.9").unwrap_err().stage(),
            Stage::ReplyIsolation
        );
    }

    #[test]
    fn blockquoted_bodies_reject_unquoted_structure() {
        for stray in [
            "Message TS: 5.5",
            "From: Owner (UOWNER)",
            "=== THREAD REPLIES (1 total) ===",
            "--- Reply 1 of 1 ---",
            "unquoted",
        ] {
            let text = parent("", &format!("> body\n{stray}"), "\n\nNo thread messages\n");
            let parsed = parse_parent(&text, TextLayout::Blockquoted, CHANNEL, TS);
            let rejected = parsed.map_or(true, |p| p.entry.decoded_body().is_err());
            assert!(rejected, "{stray}");
        }
    }

    #[test]
    fn thread_summary_requires_the_connector_shape() {
        for (line, expected) in [
            (
                "Thread: 7 replies (latest: 2026-12-11 13:31:21 EST)",
                Some(7),
            ),
            ("Thread: 1 reply (latest: now) ", Some(1)),
            ("Thread: 0 replies (latest: now)", None),
            ("Thread: 2 replies (latest: )", None),
            ("Thread: 2 replies", None),
            ("Thread: many replies (latest: now)", None),
            ("thread: 2 replies (latest: now)", None),
            ("Thread: 2 comments (latest: now)", None),
        ] {
            assert_eq!(thread_summary_count(line), expected, "{line}");
        }
    }

    #[test]
    fn diagnostics_contain_only_structure() {
        let text = format!(
            "Channel: #canary-channel (COTHER)\n\n=== THREAD PARENT MESSAGE ===\nFrom: Canary Name <canary@example.com> (UCANARY)\nTime: fixture\nMessage TS: {TS}\n> CANARY-BODY\n\nNo thread messages\n"
        );
        let error = parse_parent(&text, TextLayout::Blockquoted, CHANNEL, TS).unwrap_err();
        let rendered = error.to_string();
        assert!(rendered.contains("stage=channel_mismatch"));
        assert!(rendered.contains("layout=blockquoted"));
        assert!(rendered.contains("preamble=Channel"));
        assert!(rendered.contains("terminator=corrected"));
        for secret in ["canary", "CANARY", "COTHER", "UCANARY", TS, CHANNEL] {
            assert!(!rendered.contains(secret), "{secret}");
        }
    }
}
