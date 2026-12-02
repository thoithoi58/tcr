import Foundation

/// The words TcrBar itself says about adding and repairing a Kiro account. tcr has no Kiro
/// sign-in of its own: kiro-cli signs in, and `tcr login --from-kiro` imports that login, so
/// every line here names kiro-cli. As with ``CodexSignInCopy``, none of them words one of
/// tcr's reasons: the sheet shows tcr's `reason` and every `notice` verbatim.
public enum KiroSignInCopy {
    /// The chooser's link to the import.
    public static let importLink = "Import a kiro-cli login…"
    public static let importLinkHelp =
        "Runs tcr login --from-kiro, which imports the login kiro-cli holds on this Mac as a Kiro account."

    /// Under `Starting sign-in…`.
    public static let openingDetail = "Asking tcr to import kiro-cli's login."

    public static func importedTitle(account: String, relogin: Bool) -> String {
        relogin ? "Imported \(account) again" : "Imported \(account)"
    }

    public static let importedDetail =
        "A Kiro account, imported from kiro-cli's login. It serves kiro-cli once kiro-cli's endpoints point at tcr; the list here fills in on the next poll."

    /// Re-login on a Kiro row.
    public static let reloginHint = "Imports kiro-cli's login again"
    public static let reloginHelp =
        "Imports the login kiro-cli holds now into this account. If it has expired, run kiro-cli login first."
}
