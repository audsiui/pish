use std::sync::Arc;

use anyhow::{Context, Result};
use teloxide::prelude::*;

use crate::config::TelegramConfig;

/// The process-wide Telegram client: one `Bot`, one HTTP connection pool.
///
/// Building a `Bot` per send threw away the connection pool on every message, so
/// a multi-part reply opened a fresh TLS connection per part. One client per
/// daemon reuses the pool and keeps the token binding explicit.
pub struct TelegramClient {
    pub(crate) bot: Bot,
}

impl TelegramClient {
    pub fn new(config: &TelegramConfig) -> Result<Arc<Self>> {
        let client = teloxide::net::default_reqwest_settings()
            .pool_max_idle_per_host(8)
            .build()
            .context("构建 Telegram HTTP 客户端失败")?;
        #[cfg(test)]
        crate::perf::bump_bot_construction();
        Ok(Arc::new(Self {
            bot: Bot::with_client(config.bot_token.trim().to_string(), client),
        }))
    }
}
