import XCTest

@testable import PhoenixMobile

/// present_svg results: the reference the web accepts gets its card, and a link to the
/// result on the web; anything else is shown as it is.
final class SvgArtifactTests: XCTestCase {
    private func reference(_ overrides: [String: JSONValue] = [:]) -> String {
        var value: [String: JSONValue] = [
            "artifact_id": .string("svg_1-a"), "conversation_id": .string("conv-1"),
            "title": .string("Disk usage"), "description": .string("Sizes in GiB"),
            "width": .number(640), "height": .number(360), "validation": .string("accepted_static_svg"),
        ]
        for (key, override) in overrides { value[key] = override }
        return String(decoding: try! JSONEncoder().encode(JSONValue.object(value)), as: UTF8.self)
    }

    private func card(_ text: String, error: Bool = false, origin: ToolResultOrigin? = .init(messageID: "m-9", conversationID: "conv-1")) -> ToolResultCard {
        ToolResultCard(
            content: .object(["tool_use_id": .string("t"), "content": .string(text), "is_error": .bool(error)]),
            toolUse: ToolUseRef(name: "present_svg", input: nil),
            displayData: nil,
            origin: origin)
    }

    func testAPublishedReferenceGetsItsCard() throws {
        guard case .svgArtifact(let artifact, let messageID) = card(reference()) else { return XCTFail("reference") }
        XCTAssertEqual(artifact.title, "Disk usage")
        XCTAssertEqual(artifact.description, "Sizes in GiB")
        XCTAssertEqual(artifact.width, 640)
        XCTAssertEqual(messageID, "m-9")
        let url = try XCTUnwrap(artifact.webURL(serverURL: "https://host.local:8031", messageID: messageID))
        XCTAssertEqual(url.absoluteString, "https://host.local:8031/c/conv-1?source_transcript=conv-1#message-m-9")
    }

    func testWhatTheWebRejectsIsShownAsItIs() {
        let rejected: [String] = [
            "present_svg policy_rejection: Scripts are not allowed.",
            "{}",
            reference(["conversation_id": .string("other-conv")]),
            reference(["artifact_id": .string("svg 1")]),
            reference(["artifact_id": .string(String(repeating: "a", count: 129))]),
            reference(["title": .string("  ")]),
            reference(["title": .string(String(repeating: "t", count: 201))]),
            reference(["description": .null]),
            reference(["width": .number(0)]),
            reference(["height": .number(16_385)]),
            reference(["validation": .string("unchecked")]),
            String(repeating: " ", count: 16_385),
        ]
        for text in rejected {
            guard case .generic = card(text) else { return XCTFail(text) }
        }
        guard case .generic = card(reference(), error: true) else { return XCTFail("error") }
        guard case .generic = card(reference(), origin: nil) else { return XCTFail("no message") }
    }

    func testAUUIDConversationIdentifierInTheWebsFormsIsAccepted() {
        let uuid = "123e4567-e89b-12d3-a456-426614174000"
        for id in ["urn:uuid:\(uuid)", "{\(uuid)}"] {
            let origin = ToolResultOrigin(messageID: "m", conversationID: id)
            guard case .svgArtifact = card(reference(["conversation_id": .string(id)]), origin: origin) else { return XCTFail(id) }
        }
        let origin = ToolResultOrigin(messageID: "m", conversationID: "{\(uuid)x}")
        guard case .generic = card(reference(["conversation_id": .string("{\(uuid)x}")]), origin: origin) else { return XCTFail("bad uuid") }
    }

    func testNoLinkWithoutAWebServer() throws {
        guard case .svgArtifact(let artifact, _) = card(reference()) else { return XCTFail("reference") }
        XCTAssertNil(artifact.webURL(serverURL: "", messageID: "m"))
        XCTAssertNil(artifact.webURL(serverURL: "ftp://host", messageID: "m"))
    }
}
