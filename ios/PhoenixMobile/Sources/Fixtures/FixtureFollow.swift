#if DEBUG
import SwiftUI

/// A transcript whose reply grows each time Grow is tapped, arrives as a message each
/// time Arrive is tapped, and gets a message above it each time Steer is tapped, for
/// following with real gestures. A field brings up
/// the keyboard. With `-fixture-follow-timer`, the reply also grows by itself.
struct FixtureFollowScreen: View {
    static let timerFlag = "-fixture-follow-timer"
    /// Messages queued below the reply: twelve, taller than half the view, or the
    /// number after the flag.
    static let queueFlag = "-fixture-follow-queue"
    /// The queue is there before the transcript first appears, as a queue kept on disk
    /// is when its conversation opens.
    static let queueAtLoadFlag = "-fixture-follow-queue-at-load"

    @State private var reply = "The reply starts here."
    @State private var typed = ""
    /// As the session records it: the newest message's sequence when the reply started.
    @State private var streamStart: Int64 = 30
    @State private var grown = 0
    @State private var session: ConversationSession?
    @State private var messages = (0..<30).map { Self.message($0, "Message \($0), long enough that it takes up more than a single line of the screen.") }

    private let timed = ProcessInfo.processInfo.arguments.contains(Self.timerFlag)
    private let queueAtLoad = ProcessInfo.processInfo.arguments.contains(Self.queueAtLoadFlag)

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Button("Grow", action: grow)
                    .accessibilityIdentifier("fixture.follow.grow")
                Button("Arrive", action: arrive)
                    .accessibilityIdentifier("fixture.follow.arrive")
                Button("Steer", action: steer)
                    .accessibilityIdentifier("fixture.follow.steer")
                TextField("Type", text: $typed)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityIdentifier("fixture.follow.field")
            }
            .buttonStyle(.bordered)
            .padding(6)
            if queueAtLoad && session == nil {
                Spacer()
            } else {
                ConversationTranscriptView(
                    messages: messages, toolIndex: [:], streamingText: reply,
                    streamingRequestId: "fixture-follow", outboxSession: session,
                    streamStartSequence: streamStart)
            }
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
            let arguments = ProcessInfo.processInfo.arguments
            guard let flag = arguments.firstIndex(of: Self.queueFlag) else { return }
            let count = arguments.indices.contains(flag + 1) ? Int(arguments[flag + 1]) ?? 12 : 12
            // Never sent: the server does not exist.
            DiskStore.baseDirectory = FileManager.default.temporaryDirectory
                .appendingPathComponent("phoenix-follow-\(UUID().uuidString)")
            let session = ConversationSession(
                conversationId: "c-follow",
                api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
                connectivity: ConnectivityMonitor())
            for index in 0..<count { _ = await session.outbox.enqueue(text: "queued \(index)") }
            self.session = session
        }
        .task {
            guard timed else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(600))
                grow()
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
        streamStart = Int64(messages.count)
        reply = "The next reply starts here."
    }

    /// A message that does not end the reply, such as one sent from another device: as
    /// in the app, it is drawn below the reply that still streams.
    private func steer() {
        let index = messages.count
        messages.append(try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"follow-\#(index)","sequence_id":\#(index + 1),"message_type":"user","content":{"text":"Steered \#(index - 29), from another device."}}"#.utf8)))
    }

    private static func message(_ index: Int, _ text: String) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"follow-\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#.utf8))
    }
}
#endif
