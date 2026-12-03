import XCTest

@testable import PhoenixMobile

/// REQ-IOS-025: a send's text matches the web client's for the same draft text and
/// annotations. The expected strings in the vectors were produced by the web
/// formatter (`formatAnnotatedMessage`), from text trimmed as the web composer trims it.
final class AnnotationFormatTests: XCTestCase {
    private struct Vector: Decodable {
        struct Annotation: Decodable {
            var number: Int
            var message_id: String
            var sequence_id: Int64
            var quotation: String
            var note: String
        }

        var name: String
        var text: String
        var annotations: [Annotation]
        var expected: String
    }

    func testTheWebFormattersVectors() throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("Fixtures/annotation-format-vectors.json")
        let vectors = try JSONDecoder().decode([Vector].self, from: Data(contentsOf: url))
        XCTAssertGreaterThanOrEqual(vectors.count, 7)
        for vector in vectors {
            let annotations = vector.annotations.map {
                DraftAnnotation(
                    number: $0.number,
                    anchor: DraftTextAnchor(
                        message_id: $0.message_id, sequence_id: $0.sequence_id, block_index: 0,
                        utf16_start: 0, utf16_end: 0, quotation: $0.quotation),
                    note: $0.note)
            }
            XCTAssertEqual(AnnotationFormat.message(text: vector.text, annotations: annotations), vector.expected, vector.name)
        }
    }
}
