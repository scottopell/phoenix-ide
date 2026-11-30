import SwiftUI

enum ThirdPartyNotices {
    static let url = Bundle.main.url(forResource: "ThirdPartyNotices", withExtension: "txt")
}

struct ThirdPartyNoticesView: View {
    @State private var text = ""

    var body: some View {
        ScrollView {
            Text(text)
                .font(.caption.monospaced())
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
        }
        .navigationTitle("Third-party notices")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            text = ThirdPartyNotices.url.flatMap { try? String(contentsOf: $0, encoding: .utf8) }
                ?? "The notices are missing from this build."
        }
    }
}
