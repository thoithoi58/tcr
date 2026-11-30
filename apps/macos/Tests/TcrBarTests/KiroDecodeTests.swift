import XCTest

@testable import TcrBarCore

/// The Kiro rows of `tcr status --json`, read from the contract fixture the Rust renderer is
/// proved against (`tests/fixtures/status-contract.json`): one with a credit meter, which rides
/// the weekly slot with a 30-day length, and one login with no meter at all.
final class KiroDecodeTests: XCTestCase {

    /// `"kiro"` names a Kiro account, and both of the contract's Kiro rows decode as one,
    /// with the meter facts the wire carries.
    func testKiroRowDecodesAsKiro() throws {
        let fleet = try contractFleet()
        XCTAssertEqual(fleet.unreadable, [])
        XCTAssertEqual(try Provider.decoding("kiro"), .kiro)
        XCTAssertEqual(Provider.kiro.token, "kiro")

        let metered = try row("alice@example.com/kiro", in: fleet)
        XCTAssertEqual(metered.provider, .kiro)
        XCTAssertEqual(metered.quotaWindows, [.sevenDay])
        XCTAssertEqual(metered.sevenDayWindowMinutes, 43_200)
        XCTAssertEqual(metered.sevenDay, 0.25)

        let unmetered = try row("bob@example.com/kiro", in: fleet)
        XCTAssertEqual(unmetered.provider, .kiro)
        XCTAssertEqual(unmetered.quotaWindows, [])
        XCTAssertNil(unmetered.sevenDayWindowMinutes)
        XCTAssertTrue(fleet.holdsKiro)
        XCTAssertEqual(fleet.providers, [.anthropic, .codex, .kiro])
    }

    /// A provider this build still cannot name costs its row, Kiro's slot included: decoding
    /// `kiro` did not turn the unknown-provider rule into a default.
    func testUnknownProviderStillUnreadable() throws {
        let data = try Data(contentsOf: RealWorldDecodeTests.contractFixtureURL)
        var rows = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        let index = try XCTUnwrap(rows.firstIndex { $0["provider"] as? String == "kiro" })
        rows[index]["provider"] = "gemini"

        let fleet = try Fleet.decode(JSONSerialization.data(withJSONObject: rows))

        XCTAssertEqual(
            fleet.unreadable,
            [Fleet.UnreadableRow(index: index, message: "provider 'gemini' is newer than this TcrBar")])
        XCTAssertThrowsError(try Provider.decoding("gemini"))
    }

    /// A Kiro card says what it is after its name, always, as a Codex card does: no plan word
    /// or pill names the provider.
    func testKiroCardSummaryLabelSaysKiro() throws {
        let fleet = try contractFleet()
        let label = try row("alice@example.com/kiro", in: fleet).cardSummaryLabel(now: Date())
        XCTAssertTrue(label.hasPrefix("alice@example.com/kiro, Kiro account, "), label)
        XCTAssertFalse(label.contains("Codex"), label)
        XCTAssertFalse(label.contains("Claude"), label)
    }

    // MARK: - Helpers

    private func contractFleet() throws -> Fleet {
        try Fleet.decode(Data(contentsOf: RealWorldDecodeTests.contractFixtureURL))
    }

    private func row(_ name: String, in fleet: Fleet) throws -> Account {
        try XCTUnwrap(fleet.accounts.first { $0.name == name }, "no row named \(name)")
    }
}
