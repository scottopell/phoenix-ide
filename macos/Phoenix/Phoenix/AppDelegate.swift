import Cocoa
import SwiftUI
import WebKit
import Combine

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    private var window: NSWindow?
    private var statusWindow: NSWindow?
    private var webView: WKWebView?
    private let browserEnvironment = BrowserEnvironment()
    private var browserOperation: ServerManager.ConnectionOperationToken?
    private let hotkey = GlobalHotkeyManager()
    let serverManager = ServerManager()
    private let persistence = SettingsPersistence()
    private var cancellables = Set<AnyCancellable>()
    private var pendingConversation: QueuedConversationNavigation?
    private var pendingConversationValidationTask: Task<Void, Never>?
    private var isPrimaryWebViewAuthenticated = false
    private var hotkeyError: HotkeyError?
    private var needsOnboarding = false
    private var pendingInitialPath: String?

    func applicationDidFinishLaunching(_ notification: Notification) {
        serverManager.fetchManagedDeployment = { [weak self] origin, operation in
            guard let self else { throw ManagedLaunchdError.deploymentUnavailable }
            return try await self.fetchManagedDeployment(origin: origin, operation: operation)
        }
        if case .failure(let error) = hotkey.register(action: { [weak self] in self?.showWindow() }) {
            hotkeyError = error
            NSLog("Phoenix hotkey registration failed: \(error.localizedDescription)")
        }
        let hasSavedModeSelection = persistence.loadConnectionDraft().hasSavedModeSelection
        needsOnboarding = FirstRunDecision.shouldShowOnboarding(hasSavedModeSelection: hasSavedModeSelection)
        serverManager.$state
            .receive(on: DispatchQueue.main)
            .sink { [weak self] state in self?.updateWindowContent(for: state) }
            .store(in: &cancellables)
        showWindow()
        if !needsOnboarding {
            serverManager.connect()
        }
    }

    func finishOnboardingAndConnect(_ completion: OnboardingCompletion) {
        needsOnboarding = false
        pendingInitialPath = completion.initialPath
        serverManager.connect()
        showWindow()
    }

    func dictationDidApply(_ engine: MacDictation?) {
        browserEnvironment.primaryCoordinator?.updateLocalDictation(engine)
    }

    func settingsDidApply() {
        if needsOnboarding {
            needsOnboarding = false
            updateWindowContent(for: serverManager.state)
        }
        showWindow()
    }

    func switchAttachedOriginAndReconnect(_ origin: PhoenixOrigin) {
        guard !serverManager.managedBusy else { return }
        do {
            var draft = persistence.loadConnectionDraft().draft
            draft.mode = .attached
            draft.attachedOrigin = origin.description
            let persisted = try persistence.persist(draft: draft)
            try serverManager.reconnect(to: persisted.candidate)
        } catch {
            serverManager.showFailure(message: error.localizedDescription)
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if ReopenDecision.shouldShowMainWindow(mainWindowIsVisible: window?.isVisible == true) {
            showWindow()
        }
        return true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard case .bundled = serverManager.mode else {
            browserEnvironment.shutdown()
            return .terminateNow
        }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = "Quit Phoenix and stop the bundled server?"
        alert.informativeText = "Any active conversations, tools, terminal sessions, and browser sessions owned by this bundled Phoenix may be interrupted."
        alert.addButton(withTitle: "Quit and Stop Phoenix")
        alert.addButton(withTitle: "Cancel")
        guard alert.runModal() == .alertFirstButtonReturn else { return .terminateCancel }
        serverManager.beginTermination()
        serverManager.stop { [browserEnvironment] in
            browserEnvironment.shutdown()
            sender.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        urls.forEach(handleIncomingURL)
    }

    func showWindow() {
        if let window {
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return
        }
        let created = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1100, height: 760),
            styleMask: [.titled, .closable, .resizable, .miniaturizable],
            backing: .buffered,
            defer: false
        )
        created.title = "Phoenix"
        created.center()
        created.isReleasedWhenClosed = false
        created.delegate = self
        window = created
        updateWindowContent(for: serverManager.state)
        created.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        presentHotkeyErrorIfNeeded()
    }

    private func presentHotkeyErrorIfNeeded() {
        guard let hotkeyError else { return }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = "Global shortcut unavailable"
        alert.informativeText = hotkeyError.localizedDescription
        alert.runModal()
        self.hotkeyError = nil
    }

    @objc func reloadWebView() { webView?.reload() }

    @objc func showServerStatusWindow() {
        if let statusWindow {
            statusWindow.makeKeyAndOrderFront(nil)
            return
        }
        let created = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 680, height: 620),
            styleMask: [.titled, .closable, .resizable, .miniaturizable],
            backing: .buffered,
            defer: false
        )
        created.title = "Phoenix Connection Status"
        created.contentView = NSHostingView(rootView: ServerStatusView(serverManager: serverManager))
        created.center()
        created.isReleasedWhenClosed = false
        created.delegate = self
        statusWindow = created
        created.makeKeyAndOrderFront(nil)
    }

    private func updateWindowContent(for state: ConnectionState) {
        guard let window else { return }
        let currentOperation = serverManager.currentOperationToken
        let staleBrowserOperation = browserOperation != nil && browserOperation != currentOperation
        if pendingConversation?.reconcile(
            liveOrigin: serverManager.webOrigin,
            configuredOrigin: try? ConfigurationStore.configuredOrigin()
        ) == false {
            pendingConversationValidationTask?.cancel()
            pendingConversation = nil
        }
        if state.canDisplayWebView, let origin = serverManager.webOrigin, let mode = serverManager.mode {
            let operation = currentOperation
            if staleBrowserOperation, let browserOperation {
                browserEnvironment.closeOperationOwnedSurfaces(for: browserOperation)
                self.browserOperation = nil
                webView = nil
                pendingConversationValidationTask?.cancel()
                isPrimaryWebViewAuthenticated = false
            }
            if webView != nil { return }
            isPrimaryWebViewAuthenticated = false
            browserOperation = operation
            let initialPath = pendingInitialPath
            pendingInitialPath = nil
            let wrapper = WebViewWrapper(
                origin: origin,
                initialPath: initialPath,
                storagePartition: WebKitStoragePartition(serverMode: mode.kind, origin: origin),
                operation: operation,
                browserEnvironment: browserEnvironment,
                canDictateOnMac: { [weak self] in
                    guard let self, self.isCurrentBrowserOperation(operation), self.isPrimaryWebViewAuthenticated,
                          case .attached = mode, case .ready(_, let deployment) = self.serverManager.state else { return false }
                    return !deployment.localAccess
                },
                onWebViewReady: { [weak self] value, operation in
                    guard let self, self.isCurrentBrowserOperation(operation) else { return }
                    self.webView = value
                },
                onDeployment: { [weak self] result, operation in
                    guard let self, self.isCurrentBrowserOperation(operation) else { return }
                    switch result {
                    case .success(let deployment):
                        self.isPrimaryWebViewAuthenticated = true
                        self.serverManager.deploymentReceived(deployment, operation: operation)
                        self.validateQueuedConversationNavigationIfPossible()
                    case .failure(let error): self.serverManager.deploymentVerificationFailed(error.localizedDescription, operation: operation)
                    }
                },
                onAuthenticationRequired: { [weak self] operation in
                    guard let self, self.isCurrentBrowserOperation(operation) else { return }
                    self.isPrimaryWebViewAuthenticated = false
                    self.pendingConversationValidationTask?.cancel()
                    self.serverManager.deploymentRequiresAuthentication(operation: operation)
                    self.validateQueuedConversationNavigationIfPossible()
                }
            )
            window.contentView = NSHostingView(rootView: wrapper)
            return
        }

        if let browserOperation,
           BrowserSurfaceOwnershipDecision.shouldCloseOwnedSurfaces(
               hasBrowserOperation: true,
               stateCanDisplayWebView: state.canDisplayWebView
           ) {
            pendingConversationValidationTask?.cancel()
            browserEnvironment.closeOperationOwnedSurfaces(for: browserOperation)
            self.browserOperation = nil
        }
        if let current = webView {
            current.navigationDelegate = nil
            current.uiDelegate = nil
        }
        webView = nil
        isPrimaryWebViewAuthenticated = false
        if needsOnboarding {
            window.contentView = NSHostingView(rootView: OnboardingView { [weak self] completion in
                self?.finishOnboardingAndConnect(completion)
            })
            return
        }

        if let failure = state.failureViewModel {
            window.contentView = NSHostingView(rootView: ErrorView(
                origin: serverManager.webOrigin?.description,
                message: failure.message,
                suggestedOrigin: failure.suggestedOrigin,
                onSwitchOrigin: { [weak self] suggested in
                    self?.switchAttachedOriginAndReconnect(suggested)
                }
            ) { [weak self] in
                guard failure.allowsReconnect else { return }
                self?.serverManager.reconnect()
            })
        } else {
            window.contentView = NSHostingView(rootView: LoadingView(message: state.displayName))
        }
    }

    private func handleIncomingURL(_ url: URL) {
        guard let action = PhoenixURLAction(url: url) else { return }
        switch action {
        case .status:
            showServerStatusWindow()
            NSApp.activate(ignoringOtherApps: true)
        case .conversation(let target):
            guard let queued = QueuedConversationNavigation(
                target: target,
                liveOrigin: serverManager.webOrigin,
                configuredOrigin: try? ConfigurationStore.configuredOrigin()
            ) else { return }
            pendingConversationValidationTask?.cancel()
            pendingConversation = queued
            showWindow()
            validateQueuedConversationNavigationIfPossible()
        case .open:
            showWindow()
        }
    }

    private func isCurrentBrowserOperation(_ operation: ServerManager.ConnectionOperationToken) -> Bool {
        browserOperation == operation && serverManager.currentOperationToken == operation
    }

    private func fetchManagedDeployment(
        origin: PhoenixOrigin,
        operation: ServerManager.ConnectionOperationToken
    ) async throws -> DeploymentInfo {
        guard isCurrentBrowserOperation(operation), isPrimaryWebViewAuthenticated,
              let webView, let pageURL = webView.url, origin.exactlyMatches(pageURL) else {
            throw ManagedLaunchdError.deploymentUnavailable
        }
        let result: Any?
        do {
            result = try await webView.callAsyncJavaScript("""
                const response = await fetch('/api/deployment', {
                    credentials: 'same-origin', cache: 'no-store', redirect: 'error',
                    signal: AbortSignal.timeout(5000)
                });
                if (response.status !== 200) return null;
                return { url: response.url, json: await response.text() };
                """, arguments: [:], in: nil, contentWorld: .defaultClient)
        } catch {
            throw ManagedLaunchdError.deploymentUnavailable
        }
        guard self.webView === webView, isCurrentBrowserOperation(operation), isPrimaryWebViewAuthenticated,
              let pageURL = webView.url, origin.exactlyMatches(pageURL),
              let payload = result as? [String: String], let url = payload["url"],
              DeploymentBridgeResponseDecision.accepts(responseURL: url, expectedOrigin: origin),
              let json = payload["json"],
              let deployment = try? JSONDecoder().decode(DeploymentInfo.self, from: Data(json.utf8)) else {
            throw ManagedLaunchdError.deploymentUnavailable
        }
        return deployment
    }

    private func validateQueuedConversationNavigationIfPossible() {
        let operation = serverManager.currentOperationToken
        guard isPrimaryWebViewAuthenticated, isCurrentBrowserOperation(operation),
              let queued = pendingConversation, let validationWebView = webView,
              let validationOrigin = queued.validationOrigin(
                  liveOrigin: serverManager.webOrigin,
                  configuredOrigin: try? ConfigurationStore.configuredOrigin(),
                  authenticatedPage: validationWebView.url
              ),
              let coordinator = validationWebView.navigationDelegate as? WebViewWrapper.Coordinator,
              let document = coordinator.document else { return }
        pendingConversationValidationTask?.cancel()
        pendingConversationValidationTask = Task { @MainActor [weak self] in
            guard let self else { return }
            @MainActor func isCurrent() -> Bool {
                !Task.isCancelled
                    && self.isCurrentBrowserOperation(operation)
                    && self.serverManager.state.canDisplayWebView
                    && queued.isCurrent(self.pendingConversation)
                    && self.isPrimaryWebViewAuthenticated
                    && self.webView === validationWebView
                    && coordinator.document === document
                    && queued.validationOrigin(
                        liveOrigin: self.serverManager.webOrigin,
                        configuredOrigin: try? ConfigurationStore.configuredOrigin(),
                        authenticatedPage: validationWebView.url
                    ) == validationOrigin
            }
            guard isCurrent() else { return }
            do {
                try await self.validateConversationForNavigation(queued.target, webView: validationWebView, origin: validationOrigin)
                guard isCurrent() else { return }
                self.pendingConversation = nil
                validationWebView.load(URLRequest(url: queued.target.navigationURL(at: validationOrigin)))
            } catch {
                guard isCurrent() else { return }
                let decision = DeepLinkValidationOutcome.evaluate(error as? DeepLinkValidationError ?? .decoding(error.localizedDescription))
                if decision.shouldClearAuthenticationGate {
                    coordinator.retireDocument()
                    self.isPrimaryWebViewAuthenticated = false
                }
                if decision.shouldReenterAuthentication {
                    self.serverManager.deploymentRequiresAuthentication(operation: operation)
                    validationWebView.load(URLRequest(url: validationOrigin.url(path: "/")))
                }
                if !decision.shouldRetainPendingConversation {
                    self.pendingConversation = nil
                }
                let message = error.localizedDescription
                NSLog("Phoenix deep link rejected for %@: %@", queued.target.id.uuidString.lowercased(), message)
                if !decision.shouldRetainPendingConversation {
                    self.presentDeepLinkError(message)
                }
            }
        }
    }

    private func presentDeepLinkError(_ message: String) {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = "Conversation could not be opened"
        alert.informativeText = message
        alert.runModal()
    }

    private func validateConversationForNavigation(
        _ target: ConversationDeepLink,
        webView: WKWebView,
        origin: PhoenixOrigin
    ) async throws {
        let routeURL = target.validationURL(at: origin)
        let result = try await webView.callAsyncJavaScript("""
            const response = await window.fetch(routeURL, {
                mode: 'same-origin', credentials: 'same-origin', redirect: 'error'
            });
            let body = null;
            try { body = await response.json(); } catch (_) {}
            return { status: response.status, body, finalURL: response.url };
            """, arguments: ["routeURL": routeURL.absoluteString], in: nil, contentWorld: .defaultClient)
        try target.validateResponse(result, at: origin)
    }
}

extension AppDelegate: NSWindowDelegate {
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if sender === statusWindow {
            statusWindow = nil
            return true
        }
        sender.orderOut(nil)
        return false
    }
}
