import XCTest

@testable import TcrBarCore

/// 2026-01-01T00:00:00Z: the clock the contract fixture's timestamps are written against.
private let fixtureNow = Date(timeIntervalSince1970: 1_767_225_600)

/// A Kiro row's gates and refusals: a held, reserved or refused Kiro row is never capacity,
/// and its refusal is worded as Kiro's, never Anthropic's. Each row is the contract fixture's
/// metered Kiro row, enabled, with one fact laid over it here.
final class KiroCapacityTests: XCTestCase {

    /// A Kiro row the server holds serves nothing while the hold runs, whatever its meter.
    func testAHeldKiroRowIsNotReady() throws {
        let base = try kiro()
        XCTAssertTrue(base.isReady, "precondition: the enabled metered Kiro row is ready")

        let held = try kiro(["gate": "hold", "secondsUntilFree": 30])
        XCTAssertFalse(held.isReady, "a held Kiro row takes no request")
        XCTAssertEqual(Fleet(accounts: [held]).readyCount, 0)
    }

    /// kiro-cli cannot ask for a group, so a Kiro row in a reserved group is unreachable.
    func testAReservedKiroRowIsUnreachable() throws {
        let reserved = try kiro(["gate": "reserved"])
        XCTAssertTrue(reserved.isUnreachable)
        XCTAssertEqual(FleetTally.Kind(account: reserved), .unreachable)
        XCTAssertFalse(reserved.isReady)
    }

    /// The hold the server arms after Kiro answered 403 is a refusal, and its end is the
    /// pool's return, since it holds no window.
    func testA403HoldOnAKiroRowIsRefusedAndReturnsAtItsEnd() throws {
        let refused = try kiro([
            "gate": "refused", "freeAtMs": 1_767_225_690_000,
            "rateLimitedUntilMs": 1_767_225_690_000, "secondsUntilFree": 90,
        ])
        XCTAssertTrue(refused.isForbiddenHold)
        XCTAssertEqual(FleetTally.Kind(account: refused), .rejected)

        let pool = PoolCapacity(provider: .kiro, accounts: [refused], now: fixtureNow)
        XCTAssertEqual(pool.readyCount, 0)
        XCTAssertEqual(pool.nextReturnAtMs, 1_767_225_690_000)
    }

    /// A refused Kiro row says Kiro refused it: the pool phrase, the pill, the group box's
    /// tally, the hover help and the legacy row's spoken words. None of them names Anthropic.
    func testARefusedKiroRowIsWordedForKiro() throws {
        XCTAssertEqual(FleetTally.Kind.rejected.phrase(for: .kiro), "refused by Kiro")
        XCTAssertEqual(FleetTally.Kind.rejected.pillText(for: .kiro), "Refused")

        let rejected = try kiro(["gate": "rejected"])
        XCTAssertTrue(rejected.isRejected)
        let help = try XCTUnwrap(rejected.stateHelp)
        XCTAssertTrue(help.hasPrefix("Kiro refused this account"), help)
        XCTAssertFalse(help.contains("Anthropic"), help)
        XCTAssertEqual(
            LegacyRowCopy.rejectedSpoken(rejected, now: fixtureNow), "refused by Kiro, not in rotation")

        let section = try XCTUnwrap(
            FleetSection.sections(of: [rejected], provider: .kiro, pinning: nil).first)
        XCTAssertEqual(section.breakdown.map(section.tallyLabel), ["1 refused"])
    }

    // MARK: - Helpers

    /// The contract's metered Kiro row, enabled, with `overrides` written over it.
    private func kiro(_ overrides: [String: Any] = [:]) throws -> Account {
        let data = try Data(contentsOf: RealWorldDecodeTests.contractFixtureURL)
        let rows = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        var row = try XCTUnwrap(rows.first { $0["name"] as? String == "alice@example.com/kiro" })
        row["disabled"] = false
        for (key, value) in overrides { row[key] = value }
        let fleet = try Fleet.decode(JSONSerialization.data(withJSONObject: [row]))
        XCTAssertEqual(fleet.unreadable, [])
        return try XCTUnwrap(fleet.accounts.first)
    }
}
