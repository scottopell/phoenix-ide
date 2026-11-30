import Foundation
import PhoenixMarkdownFFI

/// `phoenix-markdown` behind its C boundary. Callable from any thread.
enum MarkdownParser {
    /// Never loses text: when the library refuses the source, or its answer
    /// cannot be read, the source is shown as it is.
    static func parse(_ source: String, firstBlockIndex: UInt32 = 0) -> MarkdownDocument {
        document(source, firstBlockIndex: firstBlockIndex)
            ?? verbatim(source, firstBlockIndex: firstBlockIndex)
    }

    /// Nil when the library refuses the source or its answer cannot be read.
    static func document(_ source: String, firstBlockIndex: UInt32) -> MarkdownDocument? {
        var source = source
        var buffer = phx_md_buf()
        let code = source.withUTF8 {
            phx_md_parse($0.baseAddress, $0.count, firstBlockIndex, &buffer)
        }
        defer { phx_md_free(buffer) }
        guard code == 0, let data = buffer.data else { return nil }
        return try? MarkdownWire.decode(Array(UnsafeBufferPointer(start: data, count: buffer.len)))
    }

    private static func verbatim(_ source: String, firstBlockIndex: UInt32) -> MarkdownDocument {
        guard !source.isEmpty else {
            return MarkdownDocument(blocks: [], nextBlockIndex: firstBlockIndex)
        }
        let text = MarkdownText(string: source, blockIndex: firstBlockIndex)
        // The library saturates too.
        let next = firstBlockIndex == .max ? .max : firstBlockIndex + 1
        return MarkdownDocument(blocks: [.source(text)], nextBlockIndex: next)
    }
}
