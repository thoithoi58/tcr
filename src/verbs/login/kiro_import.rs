//! Importing the login `kiro-cli` holds (`tcr login --from-kiro`) as a Kiro account.

use super::*;

/// `tcr login --from-kiro` — read the kiro-cli login
/// ([`crate::clients::kiro_login::read_kiro_login`]; `db` is `--kiro-db`) and write it as a Kiro
/// row: `provider: kiro`, identity (`accountUuid`) the profile ARN, so a re-import of the same
/// profile updates that row's tokens and client in place. Named `kiro-<last 6 of the profile
/// id>` unless `--name`, or an `--account` that names no row, says otherwise; an `--account`
/// that is a row must be this profile's Kiro row. The write is the one every login takes
/// ([`admit_login`], [`finish_login_account`]); nothing is written before it.
pub async fn login_from_kiro(
    config_path: &Path,
    force: bool,
    name: Option<&str>,
    account: Option<&str>,
    db: Option<&Path>,
    ui: LoginUi,
) -> anyhow::Result<String> {
    ui.install();
    let login = crate::clients::kiro_login::read_kiro_login(db)?;
    let mut account_name = None;
    if let Some(wanted) = account {
        let config = load_or_default(config_path)?;
        match config.resolve_account_or_none(wanted)? {
            Some(row) => match row.provider {
                crate::base::provider::Provider::Kiro
                    if row.account_uuid.as_deref() == Some(login.profile_arn.as_str()) => {}
                crate::base::provider::Provider::Kiro => bail!(
                    "the kiro-cli login on this machine is not '{wanted}' (another profile); \
                     nothing was written."
                ),
                crate::base::provider::Provider::Anthropic
                | crate::base::provider::Provider::Codex => bail!(
                    "'{}' is a {} account, not a Kiro one; nothing was written.",
                    row.name,
                    row.provider.as_str()
                ),
            },
            None => account_name = Some(wanted),
        }
    }
    let admitted = admit_login(config_path, force, LoginCommand::FromKiro).await?;
    admitted.require_kiro(LoginCommand::FromKiro)?;
    let config = load_or_default(config_path)?;
    let probe = crate::base::identity::probe(
        crate::base::provider::Provider::Kiro,
        "",
        Some(login.profile_arn.clone()),
        None,
        None,
    );
    // The name kiro-cli's email gives this profile, when no account holds it yet.
    let email_name = || {
        crate::clients::kiro_login::kiro_cli_email(&login.profile_arn).filter(|email| {
            config.name_free_for(&crate::base::identity::probe(
                crate::base::provider::Provider::Kiro,
                email,
                Some(login.profile_arn.clone()),
                None,
                None,
            ))
        })
    };
    let mut rename = None;
    let resolved_name = if let Some(row) = config.identity_row(&probe) {
        if let Some(explicit) = name.filter(|explicit| *explicit != row.name) {
            bail!(
                "this Kiro profile is already saved as '{}' — a re-import updates that row, \
                     so --name '{explicit}' cannot apply. Nothing was written.",
                row.name
            );
        }
        // A row still carrying the name the import made up takes the email; a chosen one stays.
        if name.is_none() && row.name == kiro_login_name(&login.profile_arn) {
            rename = email_name().map(|email| (row.clone(), email));
        }
        row.name.clone()
    } else {
        let wanted = name
            .or(account_name)
            .map(str::to_string)
            .or_else(email_name)
            .unwrap_or_else(|| kiro_login_name(&login.profile_arn));
        let this_login = crate::base::identity::probe(
            crate::base::provider::Provider::Kiro,
            &wanted,
            Some(login.profile_arn.clone()),
            None,
            None,
        );
        if !config.name_free_for(&this_login) {
            bail!(
                "'{wanted}' is already the name of another account — account names are \
                     unique. Pick a different --name. Nothing was written."
            );
        }
        wanted
    };
    let row = login.into_account(resolved_name);
    let mut saved = finish_login_account(config_path, admitted.route, &config, row).await?;
    if let Some((row, email)) = rename
        && config::rename_account_entry(config_path, &row, &email)?
    {
        prose(format_args!(
            "Renamed account '{}' to '{email}', the email kiro-cli reports. A running proxy \
                 shows the new name after its next restart.",
            row.name
        ));
        saved = email;
    }
    if matches!(ui, LoginUi::Machine) {
        ui.emit(LoginEvent::Saved { account: &saved });
    }
    Ok(saved)
}

/// `kiro-<last 6 characters of the profile id>`, the id being what follows the ARN's last `/`.
fn kiro_login_name(arn: &str) -> String {
    let id = arn.rsplit('/').next().unwrap_or(arn);
    let start = id.char_indices().rev().nth(5).map_or(0, |(at, _)| at);
    format!("kiro-{}", &id[start..])
}
