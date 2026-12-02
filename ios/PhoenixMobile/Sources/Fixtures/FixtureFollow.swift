#if DEBUG
import SwiftUI

/// A transcript whose reply grows each time Grow is tapped, for following with real
/// gestures. Nothing grows by itself.
struct FixtureFollowScreen: View {
    @State private var reply = "The reply starts here."
    @State private var grown = 0

    var body: some View {
        VStack(spacing: 0) {
            Button("Grow") {
                grown += 1
                reply += " Line \(grown) of the reply, long enough that it wraps onto another line."
            }
            .buttonStyle(.bordered)
            .padding(6)
            .accessibilityIdentifier("fixture.follow.grow")
            ConversationTranscriptView(
                messages: Self.messages, toolIndex: [:], streamingText: reply,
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
    }

    private static let messages: [Message] = (0..<30).compactMap { index in
        try? JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"follow-\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), long enough that it takes up more than a single line of the screen."}]}"#.utf8))
    }
}
#endif
