import XCTest

/// Frames read back from the app are floats that can land a hair under the 44 points they
/// were laid out at (43.999999999999886), so UI tests check a tap target through
/// `assertTapTarget`, which allows for that, never against a bare 44.
final class TapTargetAssertionTests: XCTestCase {
    func testNoUITestComparesAFrameToABare44() throws {
        let uiTests = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("UITests")
        let bare = try NSRegularExpression(pattern: #"XCTAssert\w*\(.*,\s*44(\.0)?\s*[,)]"#)
        var found: [String] = []
        let files = try XCTUnwrap(FileManager.default.enumerator(at: uiTests, includingPropertiesForKeys: nil))
        for case let file as URL in files where file.pathExtension == "swift" {
            let text = try String(contentsOf: file, encoding: .utf8)
            for (number, line) in text.split(separator: "\n", omittingEmptySubsequences: false).enumerated() {
                let line = String(line)
                if bare.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)) != nil {
                    found.append("\(file.lastPathComponent):\(number + 1)")
                }
            }
        }
        XCTAssertEqual(found, [], "use assertTapTarget")
    }
}
