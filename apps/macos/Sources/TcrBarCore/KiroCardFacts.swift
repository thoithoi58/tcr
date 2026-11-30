import Foundation

/// What a Kiro account's card says that a Claude or Codex card does not.
///
///  - **Its meter.** A Kiro login has one credit meter at most. A metered login draws one row
///    on the weekly slot, labelled by the meter's own length (``Account/windowLabel(for:)``,
///    `30d`). A login with no meter, as a company login can be, draws ``noMeterLine`` in its
///    place, and is measured and ready all the same (``Account/hasQuotaEvidence``).
///  - **Its tail.** tcr counts no Kiro tokens and holds no Kiro price, so the tail column is
///    empty rather than a `0` or a `$0.00` nobody measured.
///  - **Its sign-in.** tcr has no Kiro sign-in of its own: kiro-cli signs in, and a re-import
///    (`tcr login --from-kiro`) takes that login, so a signed-out card says both steps.
///
/// Every function answers `nil` on a Claude or Codex row, so neither card changes.
public enum KiroCardFacts {
    /// The one mute line a Kiro card draws in place of its row when the login has no meter.
    public static let noMeterLine = "No credit meter for this login"

    /// ``noMeterLine`` and its help, on a probed Kiro row that reported no meter; `nil` on
    /// every other row, an unprobed Kiro row included, which is unmeasured.
    public static func noMeter(_ account: Account) -> (text: String, help: String)? {
        guard account.provider == .kiro, account.quotaWindows == [], account.hasQuotaEvidence
        else { return nil }
        return (
            noMeterLine,
            "Kiro reported no credit meter for this login on the last successful probe, so "
                + "tcr has no figure to hold it to and serves it while it answers."
        )
    }

    /// A Kiro row's tail on its meter's row: always `nil`, because tcr counts no Kiro tokens
    /// and prices no Kiro request, and an empty column claims nothing.
    public static func tail(_ account: Account, window: Account.QuotaWindow)
        -> (text: String, help: String)?
    {
        nil
    }

    /// The sentence behind a Kiro row's state pill where the row's own ``Account/stateHelp``
    /// would say the wrong thing, or `nil`: a signed-out Kiro login, which no browser
    /// sign-in repairs. tcr's own reason is used when the server sent one.
    public static func stateHelp(_ account: Account) -> String? {
        guard account.provider == .kiro, account.health == .needsRelogin else { return nil }
        if let loginError = account.loginError, !loginError.isEmpty { return loginError }
        return "Kiro's sign-in for this login has expired. Run kiro-cli login, then Re-login "
            + "to import it again."
    }
}
