import XCTest

@testable import TcrBarCore

/// A Kiro account in the fleet-wide lines that used to key on Codex alone: tcr counts no Kiro
/// token and prices no Kiro request, and a Kiro account cannot serve `claude`. So a Kiro row
/// adds no figure to a money or Sessions line and is never counted as Claude's, and a fleet
/// with no enabled Claude account is not offered, or nagged about, routing claude.
final class KiroFleetSummaryTests: XCTestCase {

    /// A Claude+Kiro fleet's money line is Claude's own figures, on one line: Kiro's unpriced
    /// requests are not Claude's. A Kiro-only fleet has no line, never `$0.00 today`.
    func testTheMoneyLineCountsNoKiroFigure() throws {
        let claude = try contractRow("alice@example.com")
        let kiro = try contractRow("alice@example.com/kiro", unpricedToday: 3)
        let mixed = try fleet([claude, kiro])

        let lines = try XCTUnwrap(AccountsSummary.lines(mixed))
        XCTAssertEqual(lines.count, 1, "no empty second line for a provider with no figure")
        // alice's day alone: $14.1657, and 6,000,000 cache reads of 8,000,000 input-side tokens.
        XCTAssertEqual(lines[0].map(\.text), ["$14.2 today", "cache 75%"])
        XCTAssertNil(AccountsSummary.lines(try fleet([kiro])))
        XCTAssertNil(AccountsSummary.usageHelp(mixed))
    }

    /// The Sessions summary counts Claude over Claude's rows alone beside a Kiro account, and
    /// Kiro gets no group: tcr records no Kiro session or token to count.
    func testTheSessionsSummaryCountsClaudeAlone() throws {
        let kiro = try contractRow("alice@example.com/kiro")
        let mixed = try fleet([try contractRow("alice@example.com"), kiro])
        let clauses = try XCTUnwrap(SessionsCodexCopy.summaryClauses(mixed))
        XCTAssertTrue(clauses.contains { $0.hasSuffix("/1 accounts") }, "\(clauses)")
        XCTAssertFalse(clauses.contains { $0.contains("Codex") || $0.contains("Kiro") }, "\(clauses)")
    }

    /// A Kiro account cannot serve `claude`: with no enabled Claude account the route prompt
    /// is not offered and the no-requests banner does not nag.
    func testAKiroOnlyFleetIsNotAskedAboutClaude() throws {
        let kiro = try contractRow("alice@example.com/kiro")
        let kiroOnly = try fleet([kiro])
        XCTAssertFalse(ClaudeRoutePrompt.hasFleet(kiroOnly))
        XCTAssertNil(NoRequestsBanner.totalRequests(kiroOnly))

        let mixed = try fleet([try contractRow("alice@example.com"), kiro])
        XCTAssertTrue(ClaudeRoutePrompt.hasFleet(mixed))
    }

    // MARK: - Helpers

    /// The contract's row `name`, enabled and live, with `unpricedToday` unpriced requests
    /// today.
    private func contractRow(_ name: String, unpricedToday: Int = 0) throws -> [String: Any] {
        let data = try Data(contentsOf: RealWorldDecodeTests.contractFixtureURL)
        let rows = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        var row = try XCTUnwrap(rows.first { $0["name"] as? String == name }, "no row \(name)")
        row["disabled"] = false
        row["source"] = "live"
        if unpricedToday > 0, var usage = row["usage"] as? [String: Any],
            var today = usage["today"] as? [String: Any]
        {
            today["requests"] = unpricedToday
            today["unpricedRequests"] = unpricedToday
            usage["today"] = today
            row["usage"] = usage
        }
        return row
    }

    private func fleet(_ rows: [[String: Any]]) throws -> Fleet {
        let fleet = try Fleet.decode(JSONSerialization.data(withJSONObject: rows))
        XCTAssertEqual(fleet.unreadable, [])
        return fleet
    }

    /// A session Kiro answered draws Kiro's credits: alone when nothing was priced, after the
    /// dollars when Anthropic served its other turns. Before, the label read dollars only.
    func testASessionKiroServedShowsItsCredits() throws {
        let data = Data(
            #"{"sessionId":"s","firstSeenMs":0,"lastSeenMs":0,"requests":2,"costUsd":1.5,"kiroCredits":0.055666}"#
                .utf8)
        let mixed = try JSONDecoder().decode(Session.self, from: data)
        XCTAssertEqual(mixed.kiroCredits, 0.055666)
        XCTAssertEqual(mixed.costLabel, "$1.50 · 0.06 credits")

        let kiroOnly = Session(
            sessionId: "k", firstSeenMs: 0, lastSeenMs: 0, requests: 2, costUsd: 0,
            provider: .kiro, unpricedRequests: 2, kiroCredits: 0.13)
        XCTAssertEqual(kiroOnly.costLabel, "0.13 credits")
    }
}
