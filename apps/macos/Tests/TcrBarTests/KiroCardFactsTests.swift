import XCTest

@testable import TcrBarCore

/// 2026-01-01T00:00:00Z: the clock the contract fixture's timestamps are written against.
private let fixtureNow = Date(timeIntervalSince1970: 1_767_225_600)

/// What a Kiro card, line and spoken label say: a login with no credit meter is measured and
/// ready, and says so in one line; a metered login draws one row labelled by its meter's
/// length (`30d`), never a 5-hour row or "weekly". Each row is the contract fixture's.
final class KiroCardFactsTests: XCTestCase {

    /// A probed Kiro login that reported no meter (`quotaWindows: []`) is evidence: ready,
    /// counted as capacity, and drawn as the no-meter line in place of a row.
    func testUnmeteredKiroCardShowsNoMeterLineAndIsReady() throws {
        let bob = try kiro("bob@example.com/kiro")
        XCTAssertTrue(bob.hasQuotaEvidence, "a probed Kiro login with no meter is measured")
        XCTAssertTrue(bob.isReady)
        XCTAssertEqual(FleetTally.Kind(account: bob), .ok)
        XCTAssertNil(bob.stateHelp, "no 'nothing has been measured' help on a measured row")

        XCTAssertEqual(KiroCardFacts.noMeterLine, "No credit meter for this login")
        XCTAssertEqual(KiroCardFacts.noMeter(bob)?.text, "No credit meter for this login")
        XCTAssertNil(CodexCardFacts.noWindowsLine(bob), "a Kiro card never says ChatGPT's line")
        XCTAssertEqual(bob.cardRows, [])
        XCTAssertEqual(bob.lineNoWindowsText, "no credit meter")

        let label = bob.cardSummaryLabel(now: fixtureNow)
        XCTAssertTrue(label.contains("no credit meter for this login"), label)
        XCTAssertFalse(label.contains("usage windows"), label)

        XCTAssertNil(KiroCardFacts.noMeter(try kiro("alice@example.com/kiro")))
        XCTAssertNil(KiroCardFacts.noMeter(try kiro("bob@example.com/kiro", ["probeStatus": "never"])))
    }

    /// A metered Kiro login draws one credits row, labelled by its meter's length: 43200
    /// minutes is `30d`, on the card, the line and the spoken label.
    func testMeteredKiroCardShowsCreditsRowWithMonthLabel() throws {
        let alice = try kiro("alice@example.com/kiro")
        XCTAssertEqual(alice.reportedWindows, [.sevenDay])
        XCTAssertEqual(alice.windowLabel(for: .sevenDay), "30d")
        XCTAssertEqual(alice.lineSlotLabels, [nil, "30d"])
        XCTAssertEqual(alice.cardRows.map(\.window), [.sevenDay])
        XCTAssertNil(KiroCardFacts.tail(alice, window: .sevenDay), "tcr counts no Kiro tokens")

        let label = alice.cardSummaryLabel(now: fixtureNow)
        XCTAssertTrue(label.contains("30d window only"), label)
        XCTAssertTrue(label.contains("30d 25% used"), label)
        XCTAssertFalse(label.contains("weekly"), label)
        XCTAssertTrue(AccountLineFit.panelLabels([alice]).contains("30d"))
    }

    /// Before its first probe a Kiro row has said nothing about its meter, and still draws
    /// its one credits row, empty, never a 5-hour row Kiro does not have.
    func testAnUnprobedKiroCardDrawsOneEmptyCreditsRow() throws {
        let fresh = try kiro(
            "alice@example.com/kiro",
            ["probeStatus": "never", "quotaWindows": NSNull(), "sevenDay": NSNull(), "quota": NSNull()])
        XCTAssertEqual(fresh.reportedWindows, [.sevenDay])
        XCTAssertFalse(fresh.hasQuotaEvidence)
        // Its first probe may answer `30d` with the panel open; the label column is already wide.
        XCTAssertTrue(AccountLineFit.panelLabels([fresh]).contains(AccountLineFit.codexWidestLabel))
    }

    /// A signed-out Kiro login says how to get it back (kiro-cli's sign-in, then a
    /// re-import), and its Re-login runs that re-import for this row.
    func testASignedOutKiroCardSaysKiroAndReimports() throws {
        let error = "Kiro sign-in expired — run kiro-cli login, then tcr login --from-kiro"
        let out = try kiro("alice@example.com/kiro", ["status": "error", "loginError": error])
        XCTAssertEqual(out.health, .needsRelogin)
        XCTAssertEqual(out.reloginRequest, .kiroImport(account: "alice@example.com/kiro"))
        XCTAssertTrue(out.availableActions.contains(.relogin))
        XCTAssertTrue(out.reservesReloginInNameRow)
        let help = try XCTUnwrap(KiroCardFacts.stateHelp(out))
        XCTAssertTrue(help.contains("kiro-cli login"), help)
        XCTAssertFalse(help.contains("ChatGPT"), help)
        XCTAssertNil(KiroCardFacts.stateHelp(try kiro("alice@example.com/kiro")))
    }

    // MARK: - Helpers

    /// The contract's Kiro row `name`, enabled, with `overrides` written over it.
    private func kiro(_ name: String, _ overrides: [String: Any] = [:]) throws -> Account {
        let data = try Data(contentsOf: RealWorldDecodeTests.contractFixtureURL)
        let rows = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        var row = try XCTUnwrap(rows.first { $0["name"] as? String == name })
        row["disabled"] = false
        for (key, value) in overrides { row[key] = value }
        let fleet = try Fleet.decode(JSONSerialization.data(withJSONObject: [row]))
        XCTAssertEqual(fleet.unreadable, [])
        return try XCTUnwrap(fleet.accounts.first)
    }
}
