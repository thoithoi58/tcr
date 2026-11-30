import Foundation
import XCTest

@testable import TcrBarCore

/// The Kiro import: the argv it runs and what it names. Nothing here runs `tcr`.
final class LoginSessionKiroTests: XCTestCase {

    /// `tcr login --from-kiro` imports kiro-cli's own login, and a re-import names the row
    /// it repairs. It never forces past a guard, and its child's environment is unchanged.
    func testKiroImportArgv() {
        XCTAssertEqual(
            LoginSession.arguments(for: .kiroImport(account: nil)),
            ["login", "--from-kiro", "--non-interactive"])
        XCTAssertEqual(
            LoginSession.arguments(for: .kiroImport(account: "kiro-ROFILE")),
            ["login", "--from-kiro", "--non-interactive", "--account", "kiro-ROFILE"])

        let request = LoginRequest.kiroImport(account: "kiro-ROFILE")
        XCTAssertEqual(request.account, "kiro-ROFILE")
        XCTAssertFalse(request.isCodex)
        XCTAssertEqual(
            LoginSession.childEnvironment(
                for: request, inherited: ["PATH": "/usr/bin"], storedCodexExecutable: "/x/codex",
                resolvedCodexExecutable: "/y/codex"),
            ["PATH": "/usr/bin"])
    }
}
