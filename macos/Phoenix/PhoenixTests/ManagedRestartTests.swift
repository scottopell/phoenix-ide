import Foundation
import Testing
@testable import PhoenixMacCore

@MainActor
struct ManagedRestartTests {
    private static let build = BuildInfo(version: "0.13.2", gitSHA: String(repeating: "a", count: 40))
    private static let otherBuild = BuildInfo(version: "0.13.2", gitSHA: String(repeating: "b", count: 40))
    private static let transaction = "restart-fixture"
    private static let oldPID: Int32 = 41
    private static let newPID: Int32 = 42

    @Test func pollsDuringWebViewDisconnectAndReconnectsOnlyAfterCommit() async throws {
        let fixture = try Fixture()
        let restarted = Self.report(.restarting)
        let committed = Self.report(.committed, runningPID: Self.newPID)
        fixture.statusReads = [.success(restarted), .success(committed)]
        var webViewConnected = true
        fixture.onPause = {
            #expect(fixture.reconnectCalls.isEmpty)
            webViewConnected = false
        }
        fixture.onReconnect = { status in
            #expect(!webViewConnected)
            #expect(status == committed)
            webViewConnected = true
        }

        let result = try await fixture.run()

        #expect(result == ManagedRestart.Success(status: committed, agent: fixture.next))
        #expect(webViewConnected)
        #expect(fixture.events == ["restart", "status", "pause", "status", "reconnect"])
        #expect(fixture.progress == [.requesting, .prepared(fixture.handoff), .polling(restarted), .reconnecting(committed)])
    }

    @Test(arguments: [LaunchdRestartState.rejectedConcurrent, .preconditionFailed, .restartFailed, .unresolved])
    func preservesUnpreparedHandoff(state: LaunchdRestartState) async throws {
        let fixture = try Fixture()
        fixture.handoff = .init(transactionID: Self.transaction, state: state, expectedBuild: nil, previousPID: nil)

        do {
            _ = try await fixture.run()
            Issue.record("Unexpected restart success")
        } catch ManagedRestart.Failure.notPrepared(let handoff) {
            #expect(handoff == fixture.handoff)
        }
        #expect(fixture.events == ["restart"])
    }

    @Test(arguments: [LaunchdRestartState.rejectedConcurrent, .preconditionFailed, .restartFailed, .unresolved])
    func preservesTerminalNoCommitStatus(state: LaunchdRestartState) async throws {
        let fixture = try Fixture()
        let report = Self.report(state)
        fixture.statusReads = [.success(report)]

        do {
            _ = try await fixture.run()
            Issue.record("Unexpected restart success")
        } catch ManagedRestart.Failure.notCommitted(let status) {
            #expect(status == report)
        }
        #expect(fixture.events == ["restart", "status"])
    }

    @Test func lostHandoffIsNotRetried() async throws {
        let fixture = try Fixture()
        fixture.restartError = .invalidResponse

        do {
            _ = try await fixture.run()
            Issue.record("Unexpected restart success")
        } catch ManagedRestart.Failure.handoffUnavailable(let cause) {
            #expect(cause as? ManagedLaunchdError == .invalidResponse)
        }
        #expect(fixture.events == ["restart"])
    }

    @Test func stalePreparedHandoffStillTracksStatusButCannotReconnect() async throws {
        let fixture = try Fixture()
        let commit = Self.report(.committed, runningPID: Self.newPID)
        fixture.handoff = .init(transactionID: Self.transaction, state: .prepared, expectedBuild: Self.build, previousPID: 10)
        fixture.statusReads = [.success(commit)]

        do {
            _ = try await fixture.run()
            Issue.record("Unexpected restart success")
        } catch ManagedRestart.Failure.commitMismatch(let status) {
            #expect(status == commit)
        }
        #expect(fixture.events == ["restart", "status"])
    }

    @Test func transientStatusFailuresRetryOnlyStatus() async throws {
        let fixture = try Fixture()
        let committed = Self.report(.committed, runningPID: Self.newPID)
        fixture.statusReads = [.failure(.executableUnavailable), .failure(.invalidResponse), .success(committed)]

        let result = try await fixture.run()

        #expect(result.status == committed)
        #expect(fixture.events == ["restart", "status", "pause", "status", "pause", "status", "reconnect"])
        #expect(fixture.progress == [
            .requesting, .prepared(fixture.handoff), .statusUnavailable(transactionID: Self.transaction),
            .statusUnavailable(transactionID: Self.transaction), .reconnecting(committed),
        ])
    }

    @Test(arguments: [false, true])
    func unavailableStatusPreservesTransactionAndLastObservation(hadPriorStatus: Bool) async throws {
        let fixture = try Fixture()
        let prior = Self.report(.restarting)
        fixture.statusReads = hadPriorStatus ? [.success(prior), .failure(.executableUnavailable)] : [.failure(.executableUnavailable)]

        do {
            _ = try await fixture.run(maxStatusChecks: fixture.statusReads.count)
            Issue.record("Unexpected restart success")
        } catch ManagedRestart.Failure.statusUnavailable(let handoff, let lastStatus, let cause) {
            #expect(handoff == fixture.handoff)
            #expect(lastStatus == (hadPriorStatus ? prior : nil))
            #expect(cause as? ManagedLaunchdError == .executableUnavailable)
        }
        #expect(fixture.events.filter { $0 == "restart" }.count == 1)
        #expect(fixture.reconnectCalls.isEmpty)
    }

    @Test func pendingStatusDoesNotBecomeSuccessOnPollExhaustion() async throws {
        let fixture = try Fixture()
        let report = Self.report(.restarting)
        fixture.statusReads = [.success(report)]

        do {
            _ = try await fixture.run(maxStatusChecks: 1)
            Issue.record("Unexpected restart success")
        } catch ManagedRestart.Failure.statusPending(let status) {
            #expect(status == report)
        }
        #expect(fixture.events == ["restart", "status"])
    }

    @Test func mismatchedCommitCannotTriggerReconnect() async throws {
        let reports = [
            Self.report(.committed, runningPID: Self.oldPID),
            Self.report(.committed, runningPID: Self.newPID, previousPID: 13),
            Self.report(.committed, runningPID: Self.newPID, build: Self.otherBuild),
        ]
        for report in reports {
            let fixture = try Fixture()
            fixture.statusReads = [.success(report)]
            do {
                _ = try await fixture.run()
                Issue.record("Unexpected restart success")
            } catch ManagedRestart.Failure.commitMismatch(let status) {
                #expect(status == report)
            }
            #expect(fixture.events == ["restart", "status"])
        }
    }

    @Test func statusFromAnotherTransactionCannotTriggerReconnect() async throws {
        let fixture = try Fixture()
        fixture.statusReads = [.success(Self.report(.committed, runningPID: Self.newPID, transaction: "other"))]

        do {
            _ = try await fixture.run(maxStatusChecks: 1)
            Issue.record("Unexpected restart success")
        } catch ManagedRestart.Failure.statusUnavailable(let handoff, let lastStatus, let cause) {
            #expect(handoff == fixture.handoff)
            #expect(lastStatus == nil)
            #expect(cause as? ManagedLaunchdError == .transactionMismatch)
        }
        #expect(fixture.events == ["restart", "status"])
    }

    @Test func reconnectProofMustMatchExactCommittedPIDBuildOriginAndSocket() async throws {
        let reports = try [
            Self.agent(pid: Self.oldPID),
            Self.agent(pid: Self.newPID + 1),
            Self.agent(pid: Self.newPID, build: Self.otherBuild),
            Self.agent(pid: Self.newPID, rawOrigin: "https://localhost:8042"),
            Self.agent(pid: Self.newPID, socketActivated: false),
        ]
        let committed = Self.report(.committed, runningPID: Self.newPID)
        for agent in reports {
            let fixture = try Fixture()
            fixture.next = agent
            fixture.statusReads = [.success(committed)]
            do {
                _ = try await fixture.run()
                Issue.record("Unexpected restart success")
            } catch ManagedRestart.Failure.reconnectMismatch(let status) {
                #expect(status == committed)
            }
            #expect(fixture.events == ["restart", "status", "reconnect"])
        }
    }

    @Test func reconnectUnavailableRetainsCommittedStatus() async throws {
        let fixture = try Fixture()
        let committed = Self.report(.committed, runningPID: Self.newPID)
        fixture.statusReads = [.success(committed)]
        fixture.onReconnect = { _ in throw ManagedLaunchdError.deploymentUnavailable }

        do {
            _ = try await fixture.run()
            Issue.record("Unexpected restart success")
        } catch ManagedRestart.Failure.reconnectUnavailable(let status, let cause) {
            #expect(status == committed)
            #expect(cause as? ManagedLaunchdError == .deploymentUnavailable)
        }
        #expect(fixture.events == ["restart", "status", "reconnect"])
    }

    private static func report(
        _ state: LaunchdRestartState, runningPID: Int32? = nil, previousPID: Int32 = oldPID,
        build: BuildInfo = build, transaction: String = transaction
    ) -> LaunchdRestartStatus {
        .init(transactionID: transaction, state: state, expectedBuild: build, previousPID: previousPID, runningPID: runningPID)
    }

    private static func agent(
        pid: Int32, build: BuildInfo = build, rawOrigin: String = "https://localhost:8031", socketActivated: Bool = true
    ) throws -> VerifiedLocalLaunchAgent {
        try .init(
            binaryURL: URL(fileURLWithPath: "/fixture/phoenix-ide"), configURL: URL(fileURLWithPath: "/fixture/config.toml"),
            configExists: true, origin: PhoenixOrigin(rawOrigin), pid: pid, build: build, socketActivated: socketActivated
        )
    }

    @MainActor
    private final class Fixture {
        let previous: VerifiedLocalLaunchAgent
        var next: VerifiedLocalLaunchAgent
        var handoff = LaunchdRestartHandoff(transactionID: transaction, state: .prepared, expectedBuild: build, previousPID: oldPID)
        var restartError: ManagedLaunchdError?
        var statusReads: [Result<LaunchdRestartStatus, ManagedLaunchdError>] = []
        var onPause: () -> Void = {}
        var onReconnect: (LaunchdRestartStatus) throws -> Void = { _ in }
        var progress: [ManagedRestart.Progress] = []
        var events: [String] = []
        var reconnectCalls: [LaunchdRestartStatus] = []

        init() throws {
            previous = try agent(pid: oldPID)
            next = try agent(pid: newPID)
        }

        func run(maxStatusChecks: Int = 3) async throws -> ManagedRestart.Success {
            try await ManagedRestart.run(
                from: previous,
                restart: { executable in
                    #expect(executable == self.previous.binaryURL)
                    self.events.append("restart")
                    if let error = self.restartError { throw error }
                    return self.handoff
                },
                status: { executable, transactionID in
                    #expect(executable == self.previous.binaryURL)
                    #expect(transactionID == self.handoff.transactionID)
                    self.events.append("status")
                    guard !self.statusReads.isEmpty else {
                        Issue.record("Unexpected status request")
                        throw ManagedLaunchdError.invalidResponse
                    }
                    return try self.statusReads.removeFirst().get()
                },
                pause: {
                    self.events.append("pause")
                    self.onPause()
                },
                maxStatusChecks: maxStatusChecks,
                reconnect: { status in
                    self.events.append("reconnect")
                    self.reconnectCalls.append(status)
                    try self.onReconnect(status)
                    return self.next
                },
                progress: { self.progress.append($0) }
            )
        }
    }
}
