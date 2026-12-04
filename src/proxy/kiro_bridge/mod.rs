//! Serving a Claude Code request from a Kiro account: the pieces that translate between the
//! Anthropic Messages wire Claude Code speaks and the Kiro chat wire the account understands.

pub(crate) mod reply;
pub(crate) mod request;
pub(crate) mod responses_reply;
