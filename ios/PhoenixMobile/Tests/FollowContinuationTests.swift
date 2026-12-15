import Foundation
import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A conversation that continued is followed to its continuation, and a composer that
/// cannot send says why.
@MainActor
final class FollowContinuationTests: XCTestCase {
    func testTheContinuationTakesTheContinuedRoutesPlace() {
        let list = ConversationRoute("list-root")
        let old = ConversationRoute("old")
        let next = ConversationRoute("next")
        XCTAssertEqual(ConversationListView.path([list, old], replacing: old, with: next), [list, next])
        XCTAssertEqual(ConversationListView.path([old], replacing: old, with: next), [next])
        XCTAssertEqual(ConversationListView.path([list], replacing: old, with: next), [list], "not in the path")
        let exact = ConversationRoute("old", exactTranscript: true)
        XCTAssertEqual(
            ConversationListView.path([list, exact], replacing: exact, with: next), [list, exact],
            "a route to one transcript stays on it")
    }

    func testASessionKnowsItsContinuation() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-follow-\(UUID().uuidString)")
        let api = try XCTUnwrap(PhoenixAPI(
            baseURL: URL(string: "https://follow.invalid")!, password: nil, allowSelfSigned: false))
        let session = ConversationSession(conversationId: "old", api: api, connectivity: ConnectivityMonitor())
        let conversation = try JSONDecoder().decode(
            Conversation.self,
            from: Data(#"{"id":"old","slug":"old","state":{"type":"context_exhausted","summary":"s"}}"#.utf8))
        session.showLiveWithoutServer()
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: [], agentWorking: false,
            presentationMode: "done", lastSequenceId: 1,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        XCTAssertNil(session.successorConversationId)
        XCTAssertFalse(session.acceptsChatMessage)
        session.receive(.conversationUpdate(seq: 2, conversation: .object(["continued_in_conv_id": .string("next")])))
        XCTAssertEqual(session.successorConversationId, "next")
    }

    func testAComposerThatCannotSendSaysWhy() {
        let continued = ComposerClosedReason(
            state: .contextExhausted(summary: "s"), acceptsActions: true, successor: "next")
        XCTAssertEqual(continued?.successor, "next", "the continuation can be opened from the composer")
        XCTAssertEqual(continued?.text, "This conversation continued.")
        XCTAssertEqual(
            ComposerClosedReason(state: .handedOff(successorConversationId: "n"), acceptsActions: true, successor: "n")?.successor,
            "n")
        XCTAssertNotNil(ComposerClosedReason(state: .contextExhausted(summary: nil), acceptsActions: true, successor: nil))
        XCTAssertNotNil(ComposerClosedReason(state: .terminal, acceptsActions: true, successor: nil))
        XCTAssertNotNil(ComposerClosedReason(state: .idle, acceptsActions: false, successor: nil), "archived")
        XCTAssertNotNil(ComposerClosedReason(
            state: .error(message: "m", kind: .contentFilter), acceptsActions: true, successor: nil))
        // States that pass, or that take messages, say nothing here.
        XCTAssertNil(ComposerClosedReason(state: .idle, acceptsActions: true, successor: nil))
        XCTAssertNil(ComposerClosedReason(state: .awaitingLlm, acceptsActions: true, successor: nil))
        XCTAssertNil(ComposerClosedReason(state: .error(message: "m", kind: .network), acceptsActions: true, successor: nil))
    }

    /// Send that cannot send is drawn grey, not in the accent color it has when it can.
    func testSendThatCannotSendReadsAsDisabled() {
        XCTAssertEqual(ComposerInputRow.sendTint(canSend: false, isOnline: true), Color(.tertiaryLabel))
        XCTAssertEqual(ComposerInputRow.sendTint(canSend: false, isOnline: false), Color(.tertiaryLabel))
        XCTAssertEqual(ComposerInputRow.sendTint(canSend: true, isOnline: true), .accentColor)
        XCTAssertEqual(ComposerInputRow.sendTint(canSend: true, isOnline: false), .orange)
    }

    /// Offline, cached A continued in cached B, which continued in uncached C, and the
    /// product's cached fallback is A: following stops at B and never returns to A.
    func testOfflineFollowingStopsAtTheLastCachedSuccessor() {
        let successors = ["A": "B", "B": "C"]
        let cached: Set<String> = ["A", "B"]
        let fallback = { (_: String) in "A" }
        var route = "A", visited = ["A"]
        while let next = StateDetailView.followTarget(
            successor: successors[route], isOnline: false, resolve: fallback, isCached: cached.contains),
            next != route {
            XCTAssertFalse(visited.contains(next), "followed back to \(next) after \(visited)")
            guard !visited.contains(next) else { break }
            visited.append(next)
            route = next
        }
        XCTAssertEqual(visited, ["A", "B"])
        XCTAssertNil(StateDetailView.followTarget(successor: "C", isOnline: false, resolve: fallback, isCached: cached.contains))
        XCTAssertEqual(
            StateDetailView.followTarget(successor: "C", isOnline: true, resolve: { _ in "latest" }, isCached: cached.contains),
            "latest", "online, where the list resolves it")
        XCTAssertNil(StateDetailView.followTarget(successor: nil, isOnline: true, resolve: { $0 }, isCached: { _ in true }))
    }
}
