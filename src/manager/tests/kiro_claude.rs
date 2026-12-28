//! Kiro rows serving Claude `/v1/messages` requests under `kiroServesClaude`: who is eligible,
//! and how an unmetered Kiro row is ranked beside metered Anthropic rows.

use super::*;
use crate::base::provider::{ClaudeOnKiro, Provider, ProviderAsk};
use crate::records::kiro_probe::KiroModel;
use crate::records::quota::QuotaWindow;

const ARN: &str = "arn:aws:codewhisperer:us-east-1:111111111111:profile/TESTPROFILE";
const OPUS: &str = "claude-opus-4-7";
const OPUS_MAX: u64 = 200_000;

fn kiro_row(name: &str) -> Account {
    Account {
        provider: Provider::Kiro,
        account_uuid: Some(ARN.to_string()),
        access_token: "kiro-access-1".to_string(),
        refresh_token: Some("kiro-refresh-1".to_string()),
        kiro_profile_arn: Some(ARN.to_string()),
        kiro_region: Some("us-east-1".to_string()),
        ..account(name, 0)
    }
}

/// A manager over `accounts` with `kiroServesClaude` set to `on`, and every Kiro row given an
/// Opus model whose input limit is [`OPUS_MAX`].
fn fleet(accounts: Vec<Account>, on: bool) -> Arc<Manager> {
    let mut config = config_with(accounts);
    config.kiro_serves_claude = on;
    let manager = build_manager(config, counting_refresher());
    for row in manager.accounts.write().unwrap().iter_mut() {
        if row.provider == Provider::Kiro {
            row.kiro_models = vec![KiroModel {
                id: "claude-opus-4.5".to_string(),
                max_input_tokens: OPUS_MAX,
            }];
        }
    }
    manager
}

/// The ask the proxy builds for a Claude `/v1/messages` request, bridged only when the key is on.
fn claude_ask<'a>(manager: &Manager, model: &'a str, est_input_tokens: u64) -> ProviderAsk<'a> {
    ProviderAsk {
        provider: Provider::Anthropic,
        claude_on_kiro: manager.kiro_serves_claude().then_some(ClaudeOnKiro {
            model,
            est_input_tokens,
        }),
    }
}

fn pick(manager: &Manager, model: &str, est: u64, affinity: Option<u64>) -> Option<usize> {
    manager.select_with_group(
        &HashSet::new(),
        OffsetDateTime::now_utc(),
        Some(model),
        affinity,
        claude_ask(manager, model, est),
        "/v1/messages",
        None,
        None,
        None,
    )
}

/// Give `idx` a known weekly window, so it ranks by a real reset rather than as unknown quota.
fn known_weekly(manager: &Manager, idx: usize, utilization: f64) {
    let now = OffsetDateTime::now_utc();
    manager.accounts.write().unwrap()[idx].quota.seven_day = Some(QuotaWindow {
        utilization,
        reset: Some(now + Duration::days(3)),
    });
}

#[test]
fn key_off_kiro_never_serves_claude() {
    let manager = fleet(vec![account("claude", 0), kiro_row("kiro")], false);
    manager.set_disabled(0, true);
    assert_eq!(pick(&manager, OPUS, 1_000, None), None);
}

#[test]
fn key_on_kiro_serves_claude_when_family_exists() {
    let manager = fleet(vec![account("claude", 0), kiro_row("kiro")], true);
    manager.set_disabled(0, true);
    assert_eq!(pick(&manager, OPUS, 1_000, None), Some(1));
}

#[test]
fn kiro_skipped_without_family() {
    let manager = fleet(vec![account("claude", 0), kiro_row("kiro")], true);
    manager.set_disabled(0, true);
    assert_eq!(pick(&manager, OPUS, 1_000, None), Some(1), "control");
    assert_eq!(pick(&manager, "claude-fable-5-2", 1_000, None), None);
}

#[test]
fn oversize_request_skips_kiro_in_picker() {
    let manager = fleet(vec![account("claude", 0), kiro_row("kiro")], true);
    manager.set_disabled(0, true);
    assert_eq!(
        pick(&manager, OPUS, OPUS_MAX, None),
        Some(1),
        "at the limit"
    );
    assert_eq!(pick(&manager, OPUS, OPUS_MAX + 1, None), None);
}

/// **An unmetered Kiro row takes about its share of new sessions, not all of them.** It has no
/// weekly reset, which the pick reads as unknown quota and ranks first: scored that way it would
/// win every pick.
#[test]
fn unmetered_kiro_takes_its_share_not_all() {
    let manager = fleet(
        vec![account("a", 0), account("b", 0), kiro_row("kiro")],
        true,
    );
    known_weekly(&manager, 0, 0.10);
    known_weekly(&manager, 1, 0.10);
    let kiro = (0..300)
        .filter(|_| pick(&manager, OPUS, 1_000, None) == Some(2))
        .count();
    assert!((80..=120).contains(&kiro), "kiro took {kiro} of 300");
}

#[test]
fn metered_kiro_is_scored_by_its_fraction() {
    let manager = fleet(vec![account("claude", 0), kiro_row("kiro")], true);
    manager.set_disabled(0, true);
    manager.accounts.write().unwrap()[1].quota.kiro_metered = Some(true);
    known_weekly(&manager, 1, 0.10);
    assert_eq!(
        pick(&manager, OPUS, 1_000, None),
        Some(1),
        "under threshold"
    );
    known_weekly(&manager, 1, 0.99);
    assert_eq!(pick(&manager, OPUS, 1_000, None), None);
}

/// **A Kiro-pinned session whose request outgrows the model moves to Anthropic**: the pin is
/// re-keyed, since the conversation only grows.
#[test]
fn pinned_kiro_session_moves_when_oversize() {
    let manager = fleet(vec![account("claude", 0), kiro_row("kiro")], true);
    pin_session(&manager, 7, 1);
    assert_eq!(
        pick(&manager, OPUS, 1_000, Some(7)),
        Some(1),
        "pin honoured"
    );
    assert_eq!(pick(&manager, OPUS, OPUS_MAX + 1, Some(7)), Some(0));
    assert_eq!(pin_of(&manager, 7), Some(0));
}

#[test]
fn kiro_cli_requests_unchanged() {
    let manager = fleet(vec![account("claude", 0), kiro_row("kiro")], true);
    for _ in 0..10 {
        let got = manager.select_with_group(
            &HashSet::new(),
            OffsetDateTime::now_utc(),
            None,
            None,
            ProviderAsk::from(Provider::Kiro),
            "/",
            Some(crate::base::provider::KIRO_CHAT_TARGET),
            None,
            None,
        );
        assert_eq!(got, Some(1));
    }
}

/// The revalidation fallback agrees: an oversize request re-keys a Kiro pin, while a pin on
/// the other provider's account stays a divert (`revalidation_diverts_a_pin_on_the_other_...`).
#[test]
fn revalidation_rekeys_an_oversize_kiro_pin() {
    let manager = fleet(vec![account("claude", 0), kiro_row("kiro")], true);
    pin_session(&manager, 7, 1);
    let got = manager.select_revalidation(
        &HashSet::new(),
        OffsetDateTime::now_utc(),
        Some(OPUS),
        Some(7),
        claude_ask(&manager, OPUS, OPUS_MAX + 1),
        "/v1/messages",
    );
    assert_eq!(got, Some(0));
    assert_eq!(pin_of(&manager, 7), Some(0));
}

/// **A kiro-cli pool is ordered as before this key existed.** The unmetered-Kiro tie applies
/// only to a bridged Claude ask: for a plain `Provider::Kiro` ask an unmetered row keeps its
/// unknown-reset terms and wins every pick over a metered one.
#[test]
fn kiro_cli_pool_keeps_unmetered_first() {
    let manager = fleet(vec![kiro_row("metered"), kiro_row("unmetered")], false);
    manager.accounts.write().unwrap()[0].quota.kiro_metered = Some(true);
    known_weekly(&manager, 0, 0.10);
    manager.accounts.write().unwrap()[1].quota.kiro_metered = Some(false);
    for _ in 0..50 {
        let got = manager.select_with_group(
            &HashSet::new(),
            OffsetDateTime::now_utc(),
            None,
            None,
            ProviderAsk::from(Provider::Kiro),
            "/",
            Some(crate::base::provider::KIRO_CHAT_TARGET),
            None,
            None,
        );
        assert_eq!(got, Some(1));
    }
}

/// A Kiro row with no profile ARN cannot be sent a chat call, so it is never a Claude candidate:
/// otherwise every new bridged request picks it and benches it, with nothing in the log.
#[test]
fn kiro_row_without_arn_never_serves_claude() {
    let manager = fleet(
        vec![
            account("claude", 0),
            Account {
                kiro_profile_arn: None,
                ..kiro_row("kiro")
            },
        ],
        true,
    );
    manager.set_disabled(0, true);
    assert_eq!(pick(&manager, OPUS, 1_000, None), None);
}
