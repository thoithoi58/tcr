//! Which Kiro chat API each Kiro row answers ([`config::KiroApi`]), learned from its first
//! served turn and kept on the row so later turns, and later boots, never pay to find out again.

use crate::manager::*;

impl Manager {
    /// The chat API row `idx` is known to answer, `None` until a served turn has shown it.
    pub fn kiro_api(&self, idx: usize) -> Option<config::KiroApi> {
        self.account(idx, |a| a.kiro_api).flatten()
    }

    /// Record that row `idx` answers `api`: in memory at once, then on the row in the config
    /// file (`kiroApi`), through [`Self::write_through`]. A no-op when the row already says so.
    /// Blocking file I/O: call it off the async workers.
    pub fn set_kiro_api(&self, idx: usize, api: config::KiroApi) {
        let Some(api) = api.known() else {
            return;
        };
        let target = {
            let mut accounts = self
                .accounts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(account) = accounts.get_mut(idx).filter(|a| !a.removed) else {
                return;
            };
            if account.kiro_api == Some(api) {
                return;
            }
            account.kiro_api = Some(api);
            crate::base::identity::probe(
                account.provider,
                &account.name,
                account.account_uuid.clone(),
                account.org_uuid.clone(),
                account.org_name.clone(),
            )
        };
        tracing::info!(account = %target.name, index = idx, api = api.as_str(), "learned this Kiro account's chat API");
        if self.mutation_is_released() {
            return;
        }
        let Some(path) = &self.config_path else {
            return;
        };
        match self.write_through(
            path,
            |path| config::save_kiro_api(path, &target, api),
            |config| config.set_kiro_api_by_identity(&target, api),
        ) {
            Ok(config::KiroApiWrite::Updated | config::KiroApiWrite::Unchanged) => {}
            Ok(outcome) => tracing::warn!(
                account = %target.name, %outcome,
                "learned this Kiro account's chat API but could not persist it; it is re-learned after a restart"
            ),
            Err(error) => tracing::warn!(
                account = %target.name, %error,
                "learned this Kiro account's chat API but could not persist it; it is re-learned after a restart"
            ),
        }
    }
}
