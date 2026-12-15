import Foundation

struct ManagedRestart {
    enum Progress: Equatable {
        case requesting
        case prepared(LaunchdRestartHandoff)
        case polling(LaunchdRestartStatus)
        case statusUnavailable(transactionID: String)
        case reconnecting(LaunchdRestartStatus)
    }

    struct Success: Equatable {
        let status: LaunchdRestartStatus
        let agent: VerifiedLocalLaunchAgent
    }

    enum Failure: LocalizedError {
        case handoffUnavailable(any Error)
        case notPrepared(LaunchdRestartHandoff)
        case statusUnavailable(LaunchdRestartHandoff, lastStatus: LaunchdRestartStatus?, cause: any Error)
        case statusPending(LaunchdRestartStatus)
        case notCommitted(LaunchdRestartStatus)
        case commitMismatch(LaunchdRestartStatus)
        case reconnectUnavailable(LaunchdRestartStatus, cause: any Error)
        case reconnectMismatch(LaunchdRestartStatus)

        var errorDescription: String? {
            switch self {
            case .handoffUnavailable:
                "Could not confirm whether launchd accepted the restart request."
            case .notPrepared(let handoff):
                Self.noCommitMessage(handoff.state)
            case .statusUnavailable:
                "Launchd restart status is unavailable. The restart outcome is unconfirmed."
            case .statusPending:
                "Launchd did not report a final restart result before the app stopped waiting."
            case .notCommitted(let status):
                Self.noCommitMessage(status.state)
            case .commitMismatch:
                "Launchd reported a restart commit that did not match the requested server or process."
            case .reconnectUnavailable:
                "Launchd committed the restart, but the app could not verify the new connection."
            case .reconnectMismatch:
                "Launchd committed the restart, but the connection did not match the new local server."
            }
        }

        private static func noCommitMessage(_ state: LaunchdRestartState) -> String {
            switch state {
            case .rejectedConcurrent: "Launchd rejected the restart because another local server operation already owns the job."
            case .preconditionFailed: "The local server did not meet launchd’s restart requirements."
            case .restartFailed: "Launchd reported that the local server restart failed."
            case .unresolved: "Launchd could not determine whether the local server restarted."
            default: "Launchd did not confirm the local server restart."
            }
        }
    }

    @MainActor
    static func run(
        from previous: VerifiedLocalLaunchAgent,
        restart: @MainActor (URL) async throws -> LaunchdRestartHandoff,
        status: @MainActor (URL, String) async throws -> LaunchdRestartStatus,
        pause: @MainActor () async throws -> Void = { try await Task.sleep(for: .seconds(1)) },
        maxStatusChecks: Int = 251,
        statusTimeout: Duration = .seconds(250),
        reconnect: @MainActor (LaunchdRestartStatus) async throws -> VerifiedLocalLaunchAgent,
        progress: @MainActor (Progress) -> Void = { _ in }
    ) async throws -> Success {
        try Task.checkCancellation()
        progress(.requesting)
        let handoff: LaunchdRestartHandoff
        do {
            handoff = try await restart(previous.binaryURL)
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw Failure.handoffUnavailable(error)
        }
        guard handoff.state == .prepared else { throw Failure.notPrepared(handoff) }
        progress(.prepared(handoff))

        let deadline = ContinuousClock.now + statusTimeout
        var lastStatus: LaunchdRestartStatus?
        var remainingChecks = max(1, maxStatusChecks)
        while true {
            remainingChecks -= 1
            try Task.checkCancellation()
            let report: LaunchdRestartStatus
            do {
                try Task.checkCancellation()
                report = try await status(previous.binaryURL, handoff.transactionID)
                try Task.checkCancellation()
                guard report.transactionID == handoff.transactionID else { throw ManagedLaunchdError.transactionMismatch }
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                progress(.statusUnavailable(transactionID: handoff.transactionID))
                guard remainingChecks > 0, ContinuousClock.now < deadline else {
                    throw Failure.statusUnavailable(handoff, lastStatus: lastStatus, cause: error)
                }
                try await waitForNextCheck()
                continue
            }
            switch report.state {
            case .preparing, .prepared, .restarting:
                progress(.polling(report))
                guard remainingChecks > 0, ContinuousClock.now < deadline else { throw Failure.statusPending(report) }
                lastStatus = report
                try await waitForNextCheck()
            case .rejectedConcurrent, .preconditionFailed, .restartFailed, .unresolved:
                throw Failure.notCommitted(report)
            case .committed:
                guard handoff.expectedBuild == previous.build, handoff.previousPID == previous.pid,
                      report.expectedBuild == previous.build, report.previousPID == previous.pid,
                      let runningPID = report.runningPID, runningPID > 0, runningPID != previous.pid else {
                    throw Failure.commitMismatch(report)
                }
                progress(.reconnecting(report))
                let agent: VerifiedLocalLaunchAgent
                do {
                    try Task.checkCancellation()
                    agent = try await reconnect(report)
                    try Task.checkCancellation()
                } catch is CancellationError {
                    throw CancellationError()
                } catch {
                    throw Failure.reconnectUnavailable(report, cause: error)
                }
                guard agent.pid == runningPID, agent.build == previous.build,
                      agent.origin == previous.origin, agent.socketActivated else {
                    throw Failure.reconnectMismatch(report)
                }
                return Success(status: report, agent: agent)
            }
        }
        func waitForNextCheck() async throws {
            do {
                try await pause()
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                throw Failure.statusUnavailable(handoff, lastStatus: lastStatus, cause: error)
            }
        }
    }
}
