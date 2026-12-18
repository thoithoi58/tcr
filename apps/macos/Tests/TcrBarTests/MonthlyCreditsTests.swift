import XCTest

@testable import TcrBarCore

/// A credit-only Claude seat (no 5-hour or weekly window, a monthly credit cap) is measured,
/// draws no window rows, and says its cap on the line, the card and the spoken label.
final class MonthlyCreditsTests: XCTestCase {

    /// The strip segment fills by the cap left, not whole: $96 of $118 used leaves ~19%.
    func testCreditOnlySeatsStripSegmentFillsFromItsCapLeft() throws {
        let seat = try claude([
            "quotaWindows": [],
            "monthlyCredits": ["used": 96.0, "limit": 118.0, "currency": "USD"],
        ])
        guard case .room(let room, _) = StripSegmentKind(seat)
        else { return XCTFail("a read credit seat is a filled live segment") }
        XCTAssertEqual(room, 1 - 96.0 / 118.0, accuracy: 1e-9)
    }

    func testCreditOnlySeatIsMeasuredAndShowsItsMonthlyCap() throws {
        let seat = try claude([
            "quotaWindows": [],
            "monthlyCredits": ["used": 25.5, "limit": 100.0, "currency": "USD"],
        ])
        XCTAssertTrue(seat.hasQuotaEvidence, "a read monthly cap is a measurement")
        XCTAssertNotEqual(FleetTally.Kind(account: seat), .unmeasured)
        XCTAssertEqual(seat.cardRows, [], "a monthly cap is not a 5h or 7d window")
        XCTAssertEqual(seat.lineNoWindowsText, "$25.50 / $100 this month")
        XCTAssertEqual(seat.monthlyCreditsLine?.text, "Credits $25.50 / $100 this month")
        let label = seat.cardSummaryLabel(now: Date())
        XCTAssertTrue(label.contains("$25.50 / $100 this month"), label)
    }

    func testAWindowedClaudeRowSaysNoMonthlyCap() throws {
        let row = try claude([:])
        XCTAssertNil(row.monthlyCredits)
        XCTAssertNil(row.monthlyCreditsLine)
        XCTAssertNil(row.lineNoWindowsText)
    }

    /// A disabled or just-restarted credit seat has no read cap yet; its profile still says what it is.
    func testAnUnreadCreditSeatDrawsNoWindowRows() throws {
        let seat = try claude(["seatTier": "enterprise_usage_based", "probeStatus": "never"])
        XCTAssertNil(seat.monthlyCredits)
        XCTAssertEqual(seat.cardRows, [], "an unread credit seat has no 5h or 7d window either")
        XCTAssertEqual(seat.monthlyCreditsLine?.text, "Credits not read yet")
    }

    func testANonDollarCapNamesItsCurrency() {
        let cap = MonthlyCredits(used: 5, limit: 100.5, currency: "EUR")
        XCTAssertEqual(cap.lineText, "5 EUR / 100.50 EUR this month")
    }

    /// The contract's probed Claude row, with no quota reading, `overrides` written over it.
    private func claude(_ overrides: [String: Any]) throws -> Account {
        let data = try Data(contentsOf: RealWorldDecodeTests.contractFixtureURL)
        let rows = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        var row = try XCTUnwrap(rows.first { $0["name"] as? String == "alice@example.com" })
        row["disabled"] = false
        for key in ["quota", "fiveHour", "sevenDay", "sevenDayOi"] { row[key] = NSNull() }
        for (key, value) in overrides { row[key] = value }
        let fleet = try Fleet.decode(JSONSerialization.data(withJSONObject: [row]))
        XCTAssertEqual(fleet.unreadable, [])
        return try XCTUnwrap(fleet.accounts.first)
    }
}
