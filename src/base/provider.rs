//! Which upstream an account, and a request, belongs to.
//!
//! `tcr` was an Anthropic-only proxy until 2026-10: one `upstream`, one token shape, one set of
//! quota headers. Codex (the `codex` CLI on a ChatGPT login) is the second upstream. This is one
//! enum rather than a trait because there are two variants and every provider-specific site in the
//! crate is an exhaustive `match`: adding a third provider is a compiler-guided walk through each
//! of them, which is the property this crate's explicit, documented style wants.
//!
//! # Request routing
//!
//! Backend paths under `/backend-api/` belong to Codex; other paths default to Anthropic.
//! A marked ChatGPT CONNECT is the exception: its authoritative tunnel host keeps every
//! path on ChatGPT, and paths outside `/backend-api/` relay on the client's credential.
//! The proxy refuses a request that names a different host than its tunnel, and refuses
//! an Anthropic tunnel carrying a Codex backend path. Base-URL requests retain path routing.

use serde::{Deserialize, Serialize};

/// The upstream a credential belongs to. Absent on disk means [`Provider::Anthropic`], which is
/// what every account was before this type existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Anthropic,
    Codex,
    Kiro,
}

/// What a request asks of the picker: its provider, and for a Claude request a Kiro row may
/// bridge, what that row must offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderAsk<'a> {
    pub provider: Provider,
    /// `Some` only for an Anthropic `/v1/messages` request while `kiroServesClaude` is on.
    pub claude_on_kiro: Option<ClaudeOnKiro<'a>>,
}

/// A Claude request a Kiro row may serve: the requested model, whose family the row must offer,
/// and the request's estimated input size, which that model must accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeOnKiro<'a> {
    pub model: &'a str,
    pub est_input_tokens: u64,
}

impl ProviderAsk<'_> {
    /// The same ask with no input size: whether a row could answer this conversation at all.
    /// A pin too small for one request re-keys rather than diverts, since the conversation only
    /// grows.
    #[must_use]
    pub fn any_size(self) -> Self {
        Self {
            claude_on_kiro: self.claude_on_kiro.map(|claude| ClaudeOnKiro {
                est_input_tokens: 0,
                ..claude
            }),
            ..self
        }
    }
}

impl From<Provider> for ProviderAsk<'_> {
    fn from(provider: Provider) -> Self {
        Self {
            provider,
            claude_on_kiro: None,
        }
    }
}

/// The host Codex's inference and backend calls go to by default. A ChatGPT login whose workspace
/// routing names another backend origin sends them there instead, and a residency-routed or
/// FedRAMP workspace marks them with a header of its own (`openai/codex` f82e365,
/// `model-provider/src/workspace_routing.rs:12,39-77`,
/// `model-provider/src/bearer_auth_provider.rs:43-45`).
pub const CODEX_HOST: &str = "chatgpt.com";
/// Default `Config::codex_upstream`.
pub const CODEX_UPSTREAM: &str = "https://chatgpt.com";
/// Every Codex request path starts here; nothing Anthropic sends does. Classify with
/// [`Provider::of_path`]; a bare `starts_with` on this constant also matches `/backend-apix`.
pub const CODEX_PATH_PREFIX: &str = "/backend-api";
/// The Codex Responses path tcr re-credentials. Exact match, like `/v1/messages`
/// (`openai/codex` `codex-api/src/endpoint/responses.rs`).
pub const CODEX_RESPONSES_PATH: &str = "/backend-api/codex/responses";
/// Request header naming the ChatGPT account the bearer belongs to, which codex sends as
/// `ChatGPT-Account-ID` beside its bearer (`openai/codex`
/// `codex-rs/model-provider/src/bearer_auth_provider.rs`, `BearerAuthProvider::add_auth_headers`,
/// read at f82e365). tcr replaces it with the serving account's.
pub const CODEX_ACCOUNT_HEADER: &str = "chatgpt-account-id";
/// The request headers by which a ChatGPT workspace that is not served as a pooled account is
/// routed: a `us` or `us_cr` data residency's override, and FedRAMP's marker, sent `true` when
/// the login's `chatgpt_account_is_fedramp` claim is set (`openai/codex` f82e365,
/// `model-provider/src/workspace_routing.rs:12,39-77`,
/// `model-provider/src/bearer_auth_provider.rs:43-45`). A Codex request carrying either is
/// relayed on the client's own credential and never pooled (`proxy::names_codex_routing`).
pub const CODEX_ROUTING_HEADERS: [&str; 2] =
    ["x-openai-account-routing-override", "x-openai-fedramp"];
/// Sent by Codex on every turn (`codex-api/src/requests/headers.rs:8`); the session-affinity key.
pub const CODEX_SESSION_HEADER: &str = "session-id";
/// The quota probe (`backend-client/src/client/rate_limit_resets.rs:127`). No inference, no cost.
pub const CODEX_USAGE_PATH: &str = "/backend-api/wham/usage";
/// Claude's usage read: what Claude Code's `/usage` asks (measured 2026-12-26 on 2.1.358, as
/// `?cedar_ember=1`) and what the quota probe asks. No inference, no cost.
pub const CLAUDE_USAGE_PATH: &str = "/api/oauth/usage";
/// Claude's model call.
pub const CLAUDE_MESSAGES_PATH: &str = "/v1/messages";

/// Every Kiro call is `POST /`; the operation is named by this header (AWS JSON 1.0 protocol).
pub const KIRO_TARGET_HEADER: &str = "x-amz-target";
/// The three service namespaces kiro-cli's `x-amz-target` values start with. A foreign AWS
/// target (`DynamoDB_20120810.GetItem`) matches none and is not Kiro.
pub const KIRO_TARGET_PREFIXES: [&str; 3] = [
    "AmazonCodeWhispererStreamingService.",
    "AmazonCodeWhispererService.",
    "KiroControlPlaneBearerService.",
];
/// The inference operation, the one Kiro call tcr re-credentials as chat.
pub const KIRO_CHAT_TARGET: &str = "AmazonCodeWhispererStreamingService.GenerateAssistantResponse";
/// The telemetry operation; it goes to a different host than the rest.
pub const KIRO_TELEMETRY_TARGET: &str = "AmazonCodeWhispererService.SendTelemetryEvent";

/// The `x-amz-target` value of a request, if it is valid UTF-8 and present.
pub fn kiro_target(headers: &hyper::header::HeaderMap) -> Option<&str> {
    headers.get(KIRO_TARGET_HEADER)?.to_str().ok()
}

/// The host a Kiro call with `x-amz-target` `target` goes to in `region`: streaming calls to
/// `runtime`, telemetry to `q.<region>.amazonaws.com`, every other call to `management`.
pub fn kiro_host(target: &str, region: &str) -> String {
    if target.starts_with(KIRO_TARGET_PREFIXES[0]) {
        format!("runtime.{region}.kiro.dev")
    } else if target == KIRO_TELEMETRY_TARGET {
        format!("q.{region}.amazonaws.com")
    } else {
        format!("management.{region}.kiro.dev")
    }
}

/// The region of a profile ARN (`arn:aws:codewhisperer:<region>:<account>:profile/<id>`), its
/// 4th `:` field; `None` when that field is missing, empty, or not a bare region name (it is
/// spliced into a host, so a `.` or `/` could name another one).
pub fn kiro_arn_region(arn: &str) -> Option<&str> {
    arn.split(':').nth(3).filter(|region| {
        !region.is_empty()
            && region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

impl Provider {
    /// Every provider, in declaration order: what a server built from this source can store,
    /// and therefore what it advertises on its account-add route (`proxy::PROVIDERS_HEADER`).
    /// `all_holds_every_provider_exactly_once` checks it against the variant list serde's derive
    /// writes from the enum itself, so a variant that is not listed here fails that test.
    pub const ALL: [Self; 3] = [Self::Anthropic, Self::Codex, Self::Kiro];

    /// The provider whose [`Self::as_str`] is exactly `name`; `None` for a name this build does
    /// not know. The inverse of `as_str` over [`Self::ALL`], so the two cannot disagree.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.as_str() == name)
    }

    /// Which provider a request path belongs to. `path` is the query-stripped path `handle`
    /// already derives.
    pub fn of_path(path: &str) -> Self {
        if path == CODEX_PATH_PREFIX || path.starts_with("/backend-api/") {
            Self::Codex
        } else {
            Self::Anthropic
        }
    }

    /// Which provider a request belongs to: Kiro iff `x-amz-target` names a Kiro service
    /// (its calls are all `POST /`, so the path says nothing), else [`Self::of_path`].
    pub fn of_request(path: &str, headers: &hyper::header::HeaderMap) -> Self {
        match kiro_target(headers) {
            Some(t) if KIRO_TARGET_PREFIXES.iter().any(|p| t.starts_with(p)) => Self::Kiro,
            _ => Self::of_path(path),
        }
    }

    /// Is `target` (an `x-amz-target` value) the Kiro chat operation?
    pub fn is_kiro_inference(target: &str) -> bool {
        target == KIRO_CHAT_TARGET
    }

    /// Is `path` an inference call this provider re-credentials from the pool? Exact matches
    /// only: `/v1/messages/count_tokens` is inference for Anthropic (it must never be relayed with
    /// the client's own key), `/backend-api/codex/responses/anything` is not for Codex.
    pub fn is_inference_path(self, path: &str) -> bool {
        match self {
            Self::Anthropic => path == CLAUDE_MESSAGES_PATH || path == "/v1/messages/count_tokens",
            Self::Codex => matches!(
                path,
                CODEX_RESPONSES_PATH
                    | "/backend-api/codex/images/generations"
                    | "/backend-api/codex/images/edits"
                    | "/backend-api/codex/memories/trace_summarize"
                    | "/backend-api/codex/alpha/search"
            ),
            // Kiro's path is always `/`; callers with headers use `is_kiro_inference`.
            Self::Kiro => false,
        }
    }

    /// Where this provider's client reads how much of its limits is used. `None` for Kiro, whose
    /// calls all go to `/` and are named by a header.
    pub const fn usage_path(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some(CLAUDE_USAGE_PATH),
            Self::Codex => Some(CODEX_USAGE_PATH),
            Self::Kiro => None,
        }
    }

    /// Where this provider's client sends a model call.
    pub const fn model_call_path(self) -> &'static str {
        match self {
            Self::Anthropic => CLAUDE_MESSAGES_PATH,
            Self::Codex => CODEX_RESPONSES_PATH,
            Self::Kiro => "/",
        }
    }

    /// Does a request on `path` cost money on the account that serves it? Every inference call
    /// does but the token count, which Anthropic answers for free, and Kiro's own calls, which are
    /// billed in credits.
    pub fn path_spends(self, path: &str) -> bool {
        self.is_inference_path(path) && path != "/v1/messages/count_tokens"
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Codex => "codex",
            Self::Kiro => "kiro",
        }
    }

    /// May this provider's requests and accounts cross the peer mesh, carried to a peer's exit or
    /// lent as a lease? Codex stays off it in this version: a lease is sized on the lender's
    /// Anthropic windows, and the carry path builds an Anthropic URL and splices an Anthropic
    /// body. The one spelling of the rule: a provider added later answers here, and letting Codex
    /// onto the mesh is a one-line change.
    pub const fn on_peer_mesh(self) -> bool {
        match self {
            Self::Anthropic => true,
            Self::Codex | Self::Kiro => false,
        }
    }

    /// Does this provider have a Fable weekly quota bucket? It is an Anthropic fact: a Codex
    /// request whose model id merely contains "fable" never consults the bucket.
    pub const fn has_fable_bucket(self) -> bool {
        match self {
            Self::Anthropic => true,
            Self::Codex | Self::Kiro => false,
        }
    }

    /// May tcr rewrite this provider's `cache_control` breakpoints to the 1h TTL
    /// (`cacheTtlRewrite`)? The breakpoints are Anthropic's request shape; a Codex body has
    /// none, so it is never re-serialized for them.
    pub const fn rewrites_cache_ttl(self) -> bool {
        match self {
            Self::Anthropic => true,
            Self::Codex | Self::Kiro => false,
        }
    }

    /// For `#[serde(skip_serializing_if)]` on `config::Account::provider`: an Anthropic row writes
    /// no key, so an upgraded Anthropic-only config re-saves without a `provider` key.
    pub const fn is_anthropic(&self) -> bool {
        match self {
            Self::Anthropic => true,
            Self::Codex | Self::Kiro => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn of_path_puts_backend_api_under_codex_and_everything_else_under_anthropic() {
        assert_eq!(
            Provider::of_path("/backend-api/codex/responses"),
            Provider::Codex
        );
        assert_eq!(
            Provider::of_path("/backend-api/wham/usage"),
            Provider::Codex
        );
        assert_eq!(Provider::of_path("/backend-api"), Provider::Codex);
        assert_eq!(Provider::of_path("/backend-apix/evil"), Provider::Anthropic);
        assert_eq!(Provider::of_path("/v1/messages"), Provider::Anthropic);
        assert_eq!(Provider::of_path("/api/oauth/usage"), Provider::Anthropic);
        assert_eq!(Provider::of_path(""), Provider::Anthropic);
    }

    #[test]
    fn inference_paths_are_exact_matches_per_provider() {
        assert!(Provider::Anthropic.is_inference_path("/v1/messages"));
        assert!(Provider::Anthropic.is_inference_path("/v1/messages/count_tokens"));
        assert!(!Provider::Anthropic.is_inference_path("/v1/messages/"));
        assert!(Provider::Codex.is_inference_path("/backend-api/codex/responses"));
        assert!(!Provider::Codex.is_inference_path("/backend-api/codex/responses/"));
        assert!(!Provider::Codex.is_inference_path("/backend-api/wham/usage"));
        assert!(!Provider::Codex.is_inference_path("/v1/messages"));
        assert!(!Provider::Anthropic.is_inference_path("/backend-api/codex/responses"));
    }

    #[test]
    fn policy_questions_are_answered_per_provider() {
        assert!(Provider::Anthropic.on_peer_mesh());
        assert!(!Provider::Codex.on_peer_mesh());
        assert!(Provider::Anthropic.has_fable_bucket());
        assert!(!Provider::Codex.has_fable_bucket());
        assert!(Provider::Anthropic.rewrites_cache_ttl());
        assert!(!Provider::Codex.rewrites_cache_ttl());
    }

    fn target(v: &str) -> hyper::header::HeaderMap {
        let mut h = hyper::header::HeaderMap::new();
        h.insert(KIRO_TARGET_HEADER, v.parse().unwrap());
        h
    }

    #[test]
    fn of_request_classifies_each_kiro_target_namespace() {
        for t in [
            KIRO_CHAT_TARGET,
            KIRO_TELEMETRY_TARGET,
            "KiroControlPlaneBearerService.ListAvailableModels",
        ] {
            assert_eq!(Provider::of_request("/", &target(t)), Provider::Kiro);
        }
        assert!(Provider::is_kiro_inference(KIRO_CHAT_TARGET));
        assert!(!Provider::is_kiro_inference(KIRO_TELEMETRY_TARGET));
    }

    #[test]
    fn of_request_without_target_is_path_routed() {
        let none = hyper::header::HeaderMap::new();
        assert_eq!(Provider::of_request("/", &none), Provider::Anthropic);
        assert_eq!(
            Provider::of_request("/backend-api/codex/responses", &none),
            Provider::Codex
        );
    }

    #[test]
    fn of_request_ignores_foreign_amz_target() {
        assert_eq!(
            Provider::of_request("/", &target("DynamoDB_20120810.GetItem")),
            Provider::Anthropic
        );
    }

    #[test]
    fn kiro_is_not_on_peer_mesh() {
        assert!(!Provider::Kiro.on_peer_mesh());
        assert!(!Provider::Kiro.has_fable_bucket());
        assert!(!Provider::Kiro.rewrites_cache_ttl());
        assert!(!Provider::Kiro.is_inference_path("/"));
    }

    #[test]
    fn kiro_round_trips_through_serde_as_kiro() {
        assert_eq!(serde_json::to_string(&Provider::Kiro).unwrap(), "\"kiro\"");
        assert_eq!(
            serde_json::from_str::<Provider>("\"kiro\"").unwrap(),
            Provider::Kiro
        );
    }

    #[test]
    fn serde_is_lowercase_and_defaults_to_anthropic() {
        assert_eq!(
            serde_json::to_string(&Provider::Codex).unwrap(),
            "\"codex\""
        );
        assert_eq!(
            serde_json::from_str::<Provider>("\"codex\"").unwrap(),
            Provider::Codex
        );
        assert_eq!(
            serde_json::from_str::<Provider>("\"anthropic\"").unwrap(),
            Provider::Anthropic
        );
        assert!(serde_json::from_str::<Provider>("\"openai\"").is_err());
        // Case-sensitive: the on-disk spelling is exactly the lowercase one.
        assert!(serde_json::from_str::<Provider>("\"Codex\"").is_err());
        // The name logs print (`as_str`) is the name on disk (serde), for every variant.
        for p in [Provider::Anthropic, Provider::Codex] {
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
        assert_eq!(Provider::default(), Provider::Anthropic);
        assert!(Provider::Anthropic.is_anthropic());
        assert!(!Provider::Codex.is_anthropic());
    }

    /// The variant names serde's derive wrote for [`Provider`], in declaration order: the
    /// `variants` it hands `deserialize_enum`, recorded by a deserializer that reads nothing.
    fn serde_variant_names() -> &'static [&'static str] {
        use serde::de::{Error as _, Visitor};

        struct Recorder(std::cell::Cell<&'static [&'static str]>);

        impl<'de> serde::Deserializer<'de> for &Recorder {
            type Error = serde::de::value::Error;

            fn deserialize_enum<V: Visitor<'de>>(
                self,
                _name: &'static str,
                variants: &'static [&'static str],
                _visitor: V,
            ) -> Result<V::Value, Self::Error> {
                self.0.set(variants);
                Err(Self::Error::custom("recorded the variant names"))
            }

            fn deserialize_any<V: Visitor<'de>>(
                self,
                _visitor: V,
            ) -> Result<V::Value, Self::Error> {
                Err(Self::Error::custom("Provider deserializes as an enum"))
            }

            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
                byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map
                struct identifier ignored_any
            }
        }

        let recorder = Recorder(std::cell::Cell::new(&[]));
        assert!(<Provider as Deserialize>::deserialize(&recorder).is_err());
        recorder.0.get()
    }

    /// [`Provider::ALL`] holds every variant exactly once, in declaration order, which is what
    /// keeps a server from forgetting to advertise a provider it can store. The variants are read
    /// from serde's derive, the one list of them the compiler writes from the enum itself, so a
    /// variant added to the enum and not to `ALL` fails here. Neither a `match` nor a `const`
    /// can count them on stable Rust: a `match` sees only the values it is handed, and
    /// `std::mem::variant_count` is unstable. Comparing names also ties [`Provider::as_str`] to
    /// the name on disk for every variant, a future one included.
    ///
    /// Watched red: a temporary third variant, given an arm in every `match` but left out of
    /// `ALL`, fails the first assertion; a fixed count of two passed it.
    #[test]
    fn all_holds_every_provider_exactly_once() {
        let listed: Vec<&str> = Provider::ALL.iter().map(|p| p.as_str()).collect();
        assert_eq!(
            listed,
            serde_variant_names(),
            "Provider::ALL must list every variant once, in declaration order"
        );
        for provider in Provider::ALL {
            assert_eq!(serde_json::to_value(provider).unwrap(), provider.as_str());
            assert_eq!(Provider::from_name(provider.as_str()), Some(provider));
        }
        assert_eq!(
            Provider::from_name("Codex"),
            None,
            "case-sensitive, like serde"
        );
        assert_eq!(Provider::from_name("openai"), None);
    }
}
