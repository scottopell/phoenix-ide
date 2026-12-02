#if DEBUG
import SwiftUI

/// A transcript whose reply grows each time Grow is tapped and arrives as a message
/// each time Arrive is tapped, for following with real gestures. With
/// `-fixture-follow-timer`, the reply also grows by itself, and arrives after its
/// sixth growth.
struct FixtureFollowScreen: View {
    static let timerFlag = "-fixture-follow-timer"

    @State private var reply = "The reply starts here."
    @State private var grown = 0
    @State private var messages = (0..<30).map { Self.message($0, "Message \($0), long enough that it takes up more than a single line of the screen.") }

    private let timed = ProcessInfo.processInfo.arguments.contains(Self.timerFlag)

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Button("Grow", action: grow)
                    .accessibilityIdentifier("fixture.follow.grow")
                Button("Arrive", action: arrive)
                    .accessibilityIdentifier("fixture.follow.arrive")
            }
            .buttonStyle(.bordered)
            .padding(6)
            ConversationTranscriptView(
                messages: messages, toolIndex: [:], streamingText: reply,
                streamingRequestId: "fixture-follow", outboxSession: nil)
        }
        .navigationTitle("Follow")
        .navigationBarTitleDisplayMode(.inline)
        .overlay(alignment: .topLeading) {
            Color.clear.frame(width: 1, height: 1)
                .accessibilityElement()
                .accessibilityLabel("Fixture ready: follow")
                .accessibilityIdentifier("fixture.ready.follow")
        }
        .task {
            guard timed else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(600))
                grow()
                if grown == 6 { arrive() }
            }
        }
    }

    private func grow() {
        grown += 1
        reply += " Line \(grown) of the reply, long enough that it wraps onto another line."
    }

    /// The reply finishes and arrives as a message, in its place, and the next one
    /// starts below it: as in the app, nothing is added above a reply that streams.
    private func arrive() {
        let index = messages.count
        messages.append(Self.message(index, "Arrived \(index - 29), \(reply)"))
        grown = 0
        reply = "The next reply starts here."
    }

    private static func message(_ index: Int, _ text: String) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"follow-\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#.utf8))
    }
}
#endif
