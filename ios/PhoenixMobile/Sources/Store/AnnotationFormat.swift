import Foundation

/// The message text a send makes of draft text and its annotations. It matches the
/// web client's `formatAnnotatedMessage` and `formatInlineReaction` for the same
/// inputs (REQ-IOS-025).
enum AnnotationFormat {
    /// The draft text, trimmed, then each annotation in number order, separated by
    /// blank lines; empty parts are left out.
    static func message(text: String, annotations: [DraftAnnotation]) -> String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = [trimmed] + annotations.sorted { $0.number < $1.number }.map(reaction)
        return parts.filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    /// One annotation: the message it quotes, the quotation fenced so that no run of
    /// backticks in it closes the fence, then the note. The client has no occurrence
    /// token, so the message id is the identity.
    static func reaction(_ annotation: DraftAnnotation) -> String {
        let quote = annotation.anchor.quotation
        let fence = String(repeating: "`", count: max(longestBacktickRun(in: quote), 2) + 1)
        return "Regarding message #\(annotation.anchor.sequence_id) (\(annotation.anchor.message_id)):\n\n"
            + "\(fence)text\n\(quote)\n\(fence)\n\n\(annotation.note)"
    }

    private static func longestBacktickRun(in text: String) -> Int {
        var longest = 0
        var current = 0
        for character in text {
            if character == "`" {
                current += 1
                longest = max(longest, current)
            } else {
                current = 0
            }
        }
        return longest
    }
}
