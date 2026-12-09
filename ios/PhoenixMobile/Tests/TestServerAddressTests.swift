import XCTest

/// Test servers listen on 127.0.0.1, and their clients go there by that address: a
/// request to "localhost" is tried on [::1] first, where anything listening at the
/// same port answers in the test server's place.
final class TestServerAddressTests: XCTestCase {
    func testNoTestReachesItsServerByLocalhost() throws {
        let tests = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        let root = tests.deletingLastPathComponent()
        var found: [String] = []
        for folder in ["Tests", "UITests"] {
            let files = try XCTUnwrap(FileManager.default.enumerator(at: root.appendingPathComponent(folder), includingPropertiesForKeys: nil))
            for case let file as URL in files where file.pathExtension == "swift" && file.lastPathComponent != "TestServerAddressTests.swift" {
                let text = try String(contentsOf: file, encoding: .utf8)
                for (number, line) in text.split(separator: "\n", omittingEmptySubsequences: false).enumerated()
                where line.contains("://localhost") || line.contains("\"localhost\"") {
                    found.append("\(file.lastPathComponent):\(number + 1)")
                }
            }
        }
        XCTAssertEqual(found, [], "use 127.0.0.1")
    }
}
