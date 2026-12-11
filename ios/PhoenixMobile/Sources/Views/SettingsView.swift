import SwiftUI

struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    @State private var confirmClearCache = false
    /// Unsent drafts that clearing data would lose, counted when it is asked for.
    @State private var unsentDrafts = 0
    @State private var confirmSignOut = false
    @State private var confirmForgetPin = false
    /// Bumped after forgetting the pin so the static CertPinStore values
    /// re-render.
    @State private var pinRefresh = 0
    @AppStorage(CompactToolActivity.key) private var compactToolActivity = CompactToolActivity.defaultOn

    var body: some View {
        @Bindable var model = model
        NavigationStack {
            Form {
                Section("Server") {
                    LabeledContent("URL", value: model.serverURLString)
                    Toggle("Trust self-signed certificate", isOn: $model.trustSelfSigned)
                }

                Section {
                    if let pinned = CertPinStore.pinnedDescription {
                        LabeledContent("Pinned certificate") {
                            Text(pinned)
                                .font(.caption.monospaced())
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                        if CertPinStore.lastMismatchAt != nil {
                            Label(
                                "The server's certificate changed — connections are "
                                + "being rejected. If you expected this (e.g. the server "
                                + "was reinstalled), trust the new certificate below.",
                                systemImage: "exclamationmark.shield.fill")
                                .font(.caption)
                                .foregroundStyle(.red)
                        }
                        Button("Forget pinned certificate", role: .destructive) {
                            confirmForgetPin = true
                        }
                    } else {
                        Text("No certificate pinned yet — the first successful "
                            + "connection pins the server's certificate.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                } header: {
                    Text("Security")
                } footer: {
                    Text(
                        "Self-signed certificates are trusted on first use and pinned; "
                        + "a changed certificate is rejected until you explicitly re-trust it.")
                }
                .id(pinRefresh)

                Section {
                    Toggle("Compact tool activity", isOn: $compactToolActivity)
                        .accessibilityIdentifier("settings.compactToolActivity")
                } header: {
                    Text("Conversation")
                } footer: {
                    Text("Runs of tool calls are one row that opens to each call and result.")
                }

                Section {
                    Toggle(
                        "Needs-attention nudges",
                        isOn: Binding(
                            get: { model.backgroundNudgesEnabled },
                            set: { newValue in
                                Task { await model.setBackgroundNudges(newValue) }
                            }))
                    if let hint = model.nudgeAuthorizationHint {
                        Text(hint)
                            .font(.caption)
                            .foregroundStyle(.red)
                    }
                } header: {
                    Text("Notifications")
                } footer: {
                    Text(
                        "Best-effort local nudges when an agent needs you, errors, or "
                        + "finishes — checked on iOS-scheduled background refreshes "
                        + "(15+ min, not guaranteed). This is a stopgap: real-time "
                        + "push arrives with server-side notification support.")
                }

                Section("Connection") {
                    LabeledContent("Network") {
                        Label(
                            model.connectivity.isOnline ? "Online" : "Offline",
                            systemImage: model.connectivity.isOnline ? "wifi" : "wifi.slash")
                            .foregroundStyle(model.connectivity.isOnline ? .green : .orange)
                    }
                    if let refreshed = model.listStore.lastRefreshed {
                        LabeledContent("List refreshed") {
                            Text(refreshed, format: .relative(presentation: .named))
                        }
                    }
                }

                Section {
                    Button("Clear offline cache", role: .destructive) {
                        unsentDrafts = ComposerDraft.unsentCount()
                        confirmClearCache = true
                    }
                } header: {
                    Text("Storage")
                } footer: {
                    Text(
                        "Removes cached conversations and message history from this "
                        + "device. Queued unsent messages are also removed.")
                }

                Section("About") {
                    NavigationLink("Third-party notices") { ThirdPartyNoticesView() }
                }

                Section {
                    Button("Sign out", role: .destructive) {
                        unsentDrafts = ComposerDraft.unsentCount()
                        confirmSignOut = true
                    }
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .confirmationDialog(
                "Clear cached data? " + SettingsView.lost(unsentDrafts),
                isPresented: $confirmClearCache, titleVisibility: .visible
            ) {
                Button("Clear cache", role: .destructive) {
                    Task { await model.clearCache() }
                }
            }
            .confirmationDialog(
                "Sign out and forget this server? " + SettingsView.lost(unsentDrafts),
                isPresented: $confirmSignOut, titleVisibility: .visible
            ) {
                Button("Sign out", role: .destructive) {
                    Task {
                        await model.signOut()
                        dismiss()
                    }
                }
            }
            .confirmationDialog(
                "Forget the pinned certificate? The next connection will pin "
                    + "whatever certificate the server presents.",
                isPresented: $confirmForgetPin, titleVisibility: .visible
            ) {
                Button("Forget pin", role: .destructive) {
                    model.forgetPinnedCertificate()
                    pinRefresh += 1
                }
            }
        }
    }
}

extension SettingsView {
    /// What clearing local data loses, naming unsent drafts when there are any.
    static func lost(_ unsentDrafts: Int) -> String {
        let rest = "queued messages, and a chat that is still being created, will be lost."
        switch unsentDrafts {
        case 0: return "Unsent " + rest
        case 1: return "1 unsent draft, unsent " + rest
        default: return "\(unsentDrafts) unsent drafts, unsent " + rest
        }
    }
}
