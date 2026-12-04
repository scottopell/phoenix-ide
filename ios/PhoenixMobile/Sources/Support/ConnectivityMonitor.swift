import Foundation
import Network
import Observation

/// Publishes network reachability. Drives the offline banner and triggers
/// outbox drains + SSE reconnects when connectivity returns.
@MainActor
@Observable
final class ConnectivityMonitor {
    private(set) var isOnline = true
    private(set) var isConstrained = false

    private var interface: String?
    private var settling: Task<Void, Never>?
    private var settlingInterface: String?
    static let settlingTime = Duration.milliseconds(1_500)

    /// Callbacks fired when the path transitions offline -> online, or to
    /// another interface while online.
    /// Weakly-held observation would be nicer, but the set of listeners is
    /// tiny (list store + active session) and they unregister on teardown.
    /// In the order they were added: the app model, added first, acts before the
    /// sessions it owns.
    private var onRestore: [(token: UUID, callback: () -> Void)] = []
    private var onLoss: [(token: UUID, callback: () -> Void)] = []

    private let monitor = NWPathMonitor()

    init() {
        monitor.pathUpdateHandler = { [weak self] path in
            Task { @MainActor [weak self] in
                self?.apply(path)
            }
        }
        monitor.start(queue: DispatchQueue(label: "phoenix.connectivity"))
    }

    private func apply(_ path: NWPath) {
        #if DEBUG
        guard !ignoresPath else { return }
        #endif
        isConstrained = path.isConstrained || path.isExpensive
        apply(online: path.status == .satisfied, interface: path.availableInterfaces.first?.name)
    }

    private func apply(online nowOnline: Bool, interface nowInterface: String?) {
        let wasOnline = isOnline
        isOnline = nowOnline
        if nowOnline != wasOnline { settle(on: nil) }
        if nowOnline && !wasOnline {
            interface = nowInterface ?? interface
            for observer in onRestore { observer.callback() }
        } else if wasOnline && !nowOnline {
            for observer in onLoss { observer.callback() }
        } else if nowOnline, let nowInterface {
            // Cellular to Wi-Fi need not pass through offline, and what was
            // connected over the first does not move to the second. At the edge
            // of a network it can go back and forth, so it has to stay a moment.
            guard interface != nil else { return interface = nowInterface }
            settle(on: nowInterface == interface ? nil : nowInterface)
        }
    }

    private func settle(on next: String?) {
        guard next != settlingInterface else { return }
        settling?.cancel()
        settling = nil
        settlingInterface = next
        guard let next else { return }
        settling = Task { [weak self] in
            try? await Task.sleep(for: Self.settlingTime)
            guard !Task.isCancelled, let self else { return }
            settlingInterface = nil
            interface = next
            for observer in onRestore { observer.callback() }
        }
    }

    func addPathObserver(
        onRestore restore: @escaping () -> Void,
        onLoss loss: @escaping () -> Void
    ) -> UUID {
        let token = UUID()
        onRestore.append((token, restore))
        onLoss.append((token, loss))
        return token
    }

    func removePathObserver(_ token: UUID) {
        onRestore.removeAll { $0.token == token }
        onLoss.removeAll { $0.token == token }
    }

    /// Register a connectivity-restored callback. Returns a token; call
    /// `removeRestoreObserver` with it when the owner goes away.
    func addRestoreObserver(_ callback: @escaping () -> Void) -> UUID {
        let token = UUID()
        onRestore.append((token, callback))
        return token
    }

    func removeRestoreObserver(_ token: UUID) {
        onRestore.removeAll { $0.token == token }
    }

    #if DEBUG
    private var ignoresPath = false

    /// The host's own network would otherwise report over what a test sets.
    func stopObservingForTesting() {
        ignoresPath = true
        monitor.cancel()
    }

    func setOnlineForTesting(_ online: Bool) {
        apply(online: online, interface: interface)
    }

    func setInterfaceForTesting(_ name: String?) {
        apply(online: isOnline, interface: name)
    }
    #endif
}
