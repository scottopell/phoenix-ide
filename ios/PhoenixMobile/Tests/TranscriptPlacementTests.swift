import CoreGraphics
import XCTest

@testable import PhoenixMobile

/// The collection transcript's placement decisions (REQ-IOS-028, ADR-370). Each case of the
/// table is a finding from review, by the place it was found; the property test runs random
/// event sequences against a simulated transcript.
final class TranscriptPlacementTests: XCTestCase {
    typealias Geometry = TranscriptPlacement.Geometry

    private static func geometry(
        content: CGFloat = 3_000, endBelow: CGFloat = 0, replyEndBelow: CGFloat? = nil, belowReply: CGFloat = 0,
        viewport: CGFloat = 500, height: CGFloat = 500, insetBottom: CGFloat = 0, followMoves: Bool = true
    ) -> Geometry {
        Geometry(content: content, bounds: CGSize(width: 390, height: height), insetTop: 0, insetBottom: insetBottom,
                 endBelow: endBelow, replyEndBelow: replyEndBelow, belowReply: belowReply, viewport: viewport,
                 followMoves: followMoves)
    }

    /// Opened and placed at the end, then something changed: the opening is over.
    private func opened(_ geometry: Geometry = geometry()) -> TranscriptPlacement {
        var placement = TranscriptPlacement()
        XCTAssertEqual(placement.handle(.layoutPassed(geometry)), .placeEnd, "opening keeps the end")
        _ = placement.handle(.changed(arrived: false, replyBoundary: false, followMoves: true))
        return placement
    }

    /// The reader drags from the tail by `distance` toward the start and lets go.
    private func read(_ placement: inout TranscriptPlacement, by distance: CGFloat, _ geometry: Geometry) -> TranscriptPlacement.Command {
        _ = placement.handle(.readerBegan(geometry))
        var moved = geometry
        moved.endBelow += distance
        if let reply = moved.replyEndBelow { moved.replyEndBelow = reply + distance }
        _ = placement.handle(.readerMoved(from: 1_000, to: 1_000 - distance, beyondContent: false, moved))
        return placement.handle(.readerStopped(moved))
    }

    // MARK: - The findings

    /// 427: "New messages" under VoiceOver shows the end: the reader's own request.
    func test427NewMessagesShowsTheEndUnderVoiceOver() {
        var placement = opened()
        _ = read(&placement, by: 600, Self.geometry())
        _ = placement.handle(.changed(arrived: true, replyBoundary: false, followMoves: false))
        XCTAssertTrue(placement.offersNew)
        XCTAssertEqual(placement.handle(.explicitEnd), .sizeTailThenPlaceEnd)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(endBelow: 600, followMoves: false))), .placeEnd)
        XCTAssertFalse(placement.offersNew)
    }

    /// 186 and 237: a reply that starts, or replaces another, while the reader reads is
    /// offered, as a message is.
    func test186And237AReplyThatStartsOrReplacesAnotherIsAnArrival() {
        let started = TranscriptPlacement.change(
            messagesBefore: 30, after: 30, replyBefore: "", replyAfter: "Hello", requestBefore: nil, requestAfter: "r1")
        XCTAssertTrue(started.arrived)
        let replaced = TranscriptPlacement.change(
            messagesBefore: 30, after: 30, replyBefore: "Old reply", replyAfter: "New", requestBefore: "r1", requestAfter: "r2")
        XCTAssertTrue(replaced.arrived)
        XCTAssertTrue(replaced.replyBoundary)
        let grew = TranscriptPlacement.change(
            messagesBefore: 30, after: 30, replyBefore: "Hel", replyAfter: "Hello", requestBefore: "r1", requestAfter: "r1")
        XCTAssertTrue(grew.changed)
        XCTAssertFalse(grew.arrived, "a reply's growth is not an arrival")

        var placement = opened()
        _ = read(&placement, by: 600, Self.geometry())
        _ = placement.handle(.changed(arrived: replaced.arrived, replyBoundary: replaced.replyBoundary, followMoves: true))
        XCTAssertTrue(placement.offersNew, "offered to a reader")
    }

    /// 375: the opening ends with the first change of what is drawn, without a gesture.
    func test375TheOpeningEndsWithTheFirstChange() {
        var placement = TranscriptPlacement()
        _ = placement.handle(.layoutPassed(Self.geometry()))
        XCTAssertTrue(placement.opening)
        _ = placement.handle(.changed(arrived: false, replyBoundary: false, followMoves: true))
        XCTAssertFalse(placement.opening)
        // Above a tall queue, the reply's growth is now followed to the reply's end.
        _ = placement.handle(.layoutPassed(Self.geometry(endBelow: 0, replyEndBelow: -600, belowReply: 600)))
        _ = placement.handle(.replyGrewByText)
        _ = placement.handle(.replyHeightGrew)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(endBelow: 40, replyEndBelow: 40, belowReply: 600))), .placeReplyEnd)
    }

    /// 482: let go near the tail with nothing laid out during the gesture: the place is kept.
    func test482LettingGoNearTheTailKeepsThePlace() {
        var placement = opened()
        XCTAssertEqual(read(&placement, by: 50, Self.geometry()), .keep)
        XCTAssertEqual(placement.scroll.mode, .following)
    }

    /// 350: a view that becomes smaller does not latch the reply's end for the reply.
    func test350ASmallerViewDoesNotLatchTheReplysEnd() {
        var placement = opened()
        _ = placement.handle(.layoutPassed(Self.geometry(replyEndBelow: -200, belowReply: 200, viewport: 500)))
        _ = placement.handle(.layoutPassed(Self.geometry(replyEndBelow: -200, belowReply: 200, viewport: 300, height: 300)))
        XCTAssertFalse(placement.followsReplyEnd)
        XCTAssertEqual(placement.targetBelow(Self.geometry(endBelow: 10, replyEndBelow: -190, belowReply: 200, viewport: 500)), 10,
                       "larger again: the transcript's end")
    }

    /// 443: after a text size change, what is followed is placed until the rows are sized.
    func test443ATextSizeChangePlacesUntilTheRowsAreSized() {
        var placement = opened()
        _ = placement.handle(.layoutPassed(Self.geometry()))
        _ = placement.handle(.textSizeChanged)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_400, endBelow: 400))), .placeEnd)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_900, endBelow: 500))), .placeEnd)
        // The content held: placed at it in the pass before, and the size change is over.
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_900, endBelow: 0))), .keep)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_900, endBelow: 0))), .keep)
    }

    /// 470: a parse that lands after the view was placed for another reason is the reply's
    /// growth, and is followed.
    func test470AParseThatLandsAfterAPlacementIsFollowed() {
        var placement = opened()
        _ = placement.handle(.layoutPassed(Self.geometry(height: 520)))
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(height: 480))), .placeEnd, "placed for the smaller view")
        _ = placement.handle(.replyGrewByText)
        _ = placement.handle(.replyHeightGrew)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_100, endBelow: 100, height: 480))), .placeEnd)
    }

    /// 529 and 536: "New messages" sizes the end's rows, and keeps the end until they are.
    func test529NewMessagesKeepsTheEndUntilTheRowsAreSized() {
        var placement = opened()
        _ = read(&placement, by: 1_500, Self.geometry())
        XCTAssertEqual(placement.handle(.explicitEnd), .sizeTailThenPlaceEnd)
        XCTAssertTrue(placement.sizesTail)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_200))), .placeEnd)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_900, endBelow: 700))), .placeEnd)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_900))), .placeEnd)
        XCTAssertFalse(placement.keepsEnd, "settled")
    }

    /// 560 and 567: pulled past the bottom, the bounce is not the reader leaving the tail.
    func test560PullingPastTheBottomKeepsFollowing() {
        var placement = opened()
        _ = placement.handle(.readerBegan(Self.geometry()))
        _ = placement.handle(.readerMoved(from: 2_500, to: 2_650, beyondContent: true, Self.geometry(endBelow: -150)))
        XCTAssertEqual(placement.scroll.mode, .following)
    }

    /// 383 and 386: the reply's row taller with no new parse (a disclosure the reader
    /// opened) is not the reply's growth.
    func test383AHeightChangeWithoutAParseIsNotGrowth() {
        var placement = opened()
        _ = placement.handle(.layoutPassed(Self.geometry(replyEndBelow: 0)))
        _ = placement.handle(.replyHeightGrew)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_400, endBelow: 400, replyEndBelow: 400))), .keep)
        // And a parse in a later pass does not pair with it.
        _ = placement.handle(.replyGrewByText)
        XCTAssertEqual(placement.handle(.layoutPassed(Self.geometry(content: 3_400, endBelow: 400, replyEndBelow: 400))), .keep)
    }

    /// 206 and 208: another reply ends what the one before latched.
    func test206AnotherReplyEndsTheLatch() {
        var placement = opened()
        _ = placement.handle(.layoutPassed(Self.geometry(replyEndBelow: -100, belowReply: 100)))
        _ = placement.handle(.layoutPassed(Self.geometry(replyEndBelow: -400, belowReply: 400)))
        XCTAssertTrue(placement.followsReplyEnd, "grew past half the view")
        _ = placement.handle(.changed(arrived: true, replyBoundary: true, followMoves: true))
        XCTAssertFalse(placement.followsReplyEnd)
    }

    /// 582: a tap on the status bar reads only when the end is beyond the tail.
    func test582AStatusBarScrollReadsOnlyBeyondTheTail() {
        var near = opened()
        _ = near.handle(.scrolledToTop(Self.geometry(endBelow: 50)))
        XCTAssertEqual(near.scroll.mode, .following)
        var far = opened()
        _ = far.handle(.scrolledToTop(Self.geometry(endBelow: 300)))
        XCTAssertEqual(far.scroll.mode, .reading)
    }

    // MARK: - Invariants over random event sequences

    /// A simulated transcript: content, a view over it, a reply, what is below the reply.
    private struct Simulation {
        var content: CGFloat = 3_000
        var height: CGFloat = 500
        var offset: CGFloat = 2_500
        var belowReply: CGFloat = 0
        var reply = false
        var voiceOver = false

        var endBelow: CGFloat { content - (offset + height) }
        var geometry: Geometry {
            TranscriptPlacementTests.geometry(
                content: content, endBelow: endBelow, replyEndBelow: reply ? endBelow - belowReply : nil,
                belowReply: belowReply, viewport: height, height: height, followMoves: !voiceOver)
        }

        mutating func apply(_ command: TranscriptPlacement.Command) {
            switch command {
            case .keep, .sizeTailThenPlaceEnd: break
            case .placeEnd: offset = max(0, content - height)
            case .placeReplyEnd: offset = max(0, content - belowReply - height)
            }
        }
    }

    private struct Generator: RandomNumberGenerator {
        var state: UInt64
        mutating func next() -> UInt64 {
            state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
            return state
        }
    }

    func testInvariantsHoldOverRandomEventSequences() {
        var random = Generator(state: 42)
        for sequence in 0..<400 {
            var simulation = Simulation()
            var placement = TranscriptPlacement()
            simulation.apply(placement.handle(.layoutPassed(simulation.geometry)))
            var explicit = false
            for step in 0..<40 {
                let where_ = "sequence \(sequence), step \(step)"
                let reading = placement.scroll.mode == .reading && !explicit
                var commands: [TranscriptPlacement.Command] = []
                var followTrigger = false
                func send(_ event: TranscriptPlacement.Event) {
                    let command = placement.handle(event)
                    commands.append(command)
                    simulation.apply(command)
                }
                let kind = Int.random(in: 0..<9, using: &random)
                followTrigger = kind <= 2
                switch kind {
                case 0, 1:
                    // The reply grows by its text.
                    if !simulation.reply {
                        simulation.reply = true
                        send(.changed(arrived: true, replyBoundary: false, followMoves: !simulation.voiceOver))
                    }
                    simulation.content += CGFloat.random(in: 10...120, using: &random)
                    send(.replyGrewByText)
                    send(.replyHeightGrew)
                case 2:
                    // A message arrives below.
                    simulation.content += CGFloat.random(in: 40...300, using: &random)
                    if simulation.reply { simulation.belowReply += 80 }
                    send(.changed(arrived: true, replyBoundary: false, followMoves: !simulation.voiceOver))
                case 3:
                    // The reader drags toward the start and lets go.
                    let distance = CGFloat.random(in: 0...900, using: &random)
                    send(.readerBegan(simulation.geometry))
                    let from = simulation.offset
                    simulation.offset = max(0, simulation.offset - distance)
                    send(.readerMoved(from: from, to: simulation.offset, beyondContent: false, simulation.geometry))
                    send(.readerStopped(simulation.geometry))
                case 4:
                    // A reply ends, or another replaces it.
                    if simulation.reply {
                        let replaced = Bool.random(using: &random)
                        simulation.reply = replaced
                        simulation.belowReply = 0
                        send(.changed(arrived: true, replyBoundary: true, followMoves: !simulation.voiceOver))
                        XCTAssertFalse(placement.followsReplyEnd, "\(where_): a new reply inherits no latch")
                    }
                case 5:
                    // The reader opens something in the reply: taller, with no new parse.
                    simulation.content += CGFloat.random(in: 50...400, using: &random)
                    send(.replyHeightGrew)
                case 6:
                    send(.explicitEnd)
                    explicit = true
                case 7:
                    simulation.voiceOver.toggle()
                default:
                    break
                }
                // The rows are laid out until the content holds.
                for _ in 0..<3 { send(.layoutPassed(simulation.geometry)) }
                if reading, kind != 6 {
                    XCTAssertFalse(commands.contains { $0 == .placeEnd || $0 == .placeReplyEnd },
                                   "\(where_): a reader is not moved: \(commands)")
                }
                if explicit {
                    XCTAssertEqual(simulation.endBelow, 0, accuracy: 0.5, "\(where_): an explicit request ends at the end")
                    XCTAssertFalse(placement.keepsEnd, "\(where_): and settles")
                    explicit = false
                }
                // After the reply grew or something arrived (not a disclosure the reader opened).
                if followTrigger, placement.scroll.mode == .following, !simulation.voiceOver, !placement.moving, !placement.opening {
                    XCTAssertLessThanOrEqual(
                        placement.targetBelow(simulation.geometry), 0.5,
                        "\(where_): a follower's target is in view once the layout settles")
                }
            }
        }
    }
}
