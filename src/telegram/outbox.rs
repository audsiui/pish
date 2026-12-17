use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use teloxide::types::MessageId;

use crate::config::TelegramConfig;
use crate::daemon::AppState;
use crate::store::Store;

/// A redelivery after a crash may already have reached the chat; say so.
pub const RECOVERED_PREFIX: &str = "♻️ Recovered reply — may be a duplicate\n\n";
const MAX_ATTEMPTS: i64 = 3;
const MAX_AGE_SECONDS: i64 = 24 * 60 * 60;
const BATCH_SIZE: usize = 20;
const WORKER_INTERVAL: Duration = Duration::from_secs(5);
const PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn retry_at(delay_seconds: u64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(delay_seconds as i64))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn age_seconds(created_at: &str) -> i64 {
    created_at
        .parse::<chrono::DateTime<chrono::Utc>>()
        .map(|created| (chrono::Utc::now() - created).num_seconds())
        .unwrap_or(0)
}

/// Backoff for one failed delivery: honour the API's `retry after Ns`, else
/// 30s then 120s. Clamped so a hostile header cannot park the message forever.
fn retry_delay(error: &str, attempts: i64) -> u64 {
    crate::turn_loop::retry::retry_after_seconds(error)
        .unwrap_or(if attempts <= 1 { 30 } else { 120 })
        .clamp(30, 3600)
}

pub trait TelegramSender: Send + Sync {
    fn send<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        reply_to: Option<MessageId>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<i32>>> + Send + 'a>>;
}

pub struct BotSender {
    pub client: Arc<crate::telegram::TelegramClient>,
    pub config: TelegramConfig,
}

impl TelegramSender for BotSender {
    fn send<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        reply_to: Option<MessageId>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<i32>>> + Send + 'a>> {
        let (client, config) = (self.client.clone(), self.config.clone());
        Box::pin(async move {
            crate::telegram::send_text_with_id(&client, &config, chat_id, text, reply_to).await
        })
    }
}

/// The shared sender for one `AppState`; `None` when Telegram is not enabled.
fn bot_sender(state: &AppState) -> Option<BotSender> {
    state.telegram_client.get().map(|client| BotSender {
        client: client.clone(),
        config: state.config.telegram.clone(),
    })
}

/// Queue a final reply and try to deliver it immediately. Only a failed
/// enqueue is an error: a failed send stays pending for the worker.
///
/// The `bool` is whether this call delivered the text now. `false` means it
/// did not: the row is normally pending for the worker, but a claim or retry
/// bookkeeping failure can also leave it held until recovery.
///
/// The reply anchor lives only in this call: the ledger has no column for it, so
/// a retry, a crash recovery or a restart delivers the same text unanchored
/// rather than paying for a migration.
pub async fn enqueue_and_send(
    state: &AppState,
    chat_id: i64,
    text: &str,
    reply_to: Option<MessageId>,
) -> anyhow::Result<bool> {
    let store = state.sessions.store();
    let row = store
        .enqueue_telegram_message(chat_id, text, "final")
        .await?;
    match bot_sender(state) {
        Some(sender) => Ok(flush_one_with(store, &row, &sender, reply_to).await),
        None => Ok(false),
    }
}

/// Same ledger semantics as `enqueue_and_send`, with an injectable sender so a
/// background delivery path can be tested without a live bot.
pub async fn enqueue_and_send_with(
    state: &AppState,
    chat_id: i64,
    text: &str,
    reply_to: Option<MessageId>,
    sender: &dyn TelegramSender,
) -> anyhow::Result<bool> {
    let store = state.sessions.store();
    let row = store
        .enqueue_telegram_message(chat_id, text, "final")
        .await?;
    Ok(flush_one_with(store, &row, sender, reply_to).await)
}

async fn flush_one_with(
    store: &Store,
    row: &crate::store::TelegramOutboxRow,
    sender: &dyn TelegramSender,
    reply_to: Option<MessageId>,
) -> bool {
    if row.status != "pending" {
        return false;
    }
    let id = row.id.as_str();
    match store.claim_telegram_message(id).await {
        Ok(true) => {}
        Ok(false) => return false,
        Err(err) => {
            log::warn!("认领 Telegram outbox 失败: {err:#}");
            return false;
        }
    }

    let text = if row.recovered == 1 && !row.text.starts_with(RECOVERED_PREFIX) {
        format!("{RECOVERED_PREFIX}{}", row.text)
    } else {
        row.text.clone()
    };

    match sender.send(row.chat_id, &text, reply_to).await {
        Ok(message_id) => {
            if let Err(err) = store
                .mark_telegram_delivered(id, message_id.map(i64::from))
                .await
            {
                log::warn!("标记 Telegram 投递成功失败: {err:#}");
            }
            log::info!(
                "Telegram outbox 已投递: 编号={id} 会话={} 消息编号={message_id:?} 尝试次数={}",
                row.chat_id,
                row.attempts + 1,
            );
            true
        }
        Err(err) => {
            let error = format!("{err:#}");
            let attempts = row.attempts + 1;
            if attempts >= MAX_ATTEMPTS || age_seconds(&row.created_at) > MAX_AGE_SECONDS {
                log::warn!("Telegram 投递放弃（第 {attempts} 次失败）: {error}");
                if let Err(mark_err) = store.mark_telegram_abandoned(id, &error).await {
                    log::warn!("标记 Telegram 投递放弃失败: {mark_err:#}");
                }
            } else {
                let delay = retry_delay(&error, attempts);
                let next = retry_at(delay);
                log::warn!("Telegram 投递失败，{delay}s 后重试: {error}");
                if let Err(mark_err) = store.mark_telegram_retry(id, &next, &error).await {
                    log::warn!("标记 Telegram 重试失败: {mark_err:#}");
                }
            }
            false
        }
    }
}

pub async fn flush_due(state: &AppState) -> usize {
    let Some(sender) = bot_sender(state) else {
        return 0;
    };
    flush_due_with(state.sessions.store(), &sender).await
}

async fn flush_due_with(store: &Store, sender: &dyn TelegramSender) -> usize {
    let due = match store.due_telegram_messages(&now(), BATCH_SIZE).await {
        Ok(due) => due,
        Err(err) => {
            log::warn!("读取待投递 Telegram 消息失败: {err:#}");
            return 0;
        }
    };
    let mut delivered = 0;
    for row in due {
        // A retry has no trigger in hand: the ledger never stored one.
        if flush_one_with(store, &row, sender, None).await {
            delivered += 1;
        }
    }
    delivered
}

/// Return crashed `sending` rows to the queue. Sending waits for the worker's
/// first pass so startup never blocks on the network.
pub async fn recover_on_start(state: &AppState) -> anyhow::Result<usize> {
    let recovered = state
        .sessions
        .store()
        .recover_sending_telegram_messages(&now())
        .await?;
    if recovered > 0 {
        log::warn!("恢复 {recovered} 条未确认的 Telegram 投递（可能重复）");
    }
    Ok(recovered)
}

pub async fn run_worker(state: Arc<AppState>) {
    let mut prune = tokio::time::interval(PRUNE_INTERVAL);
    prune.tick().await;
    loop {
        flush_due(&state).await;
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = tokio::time::sleep(WORKER_INTERVAL) => {}
            _ = prune.tick() => {
                match state.sessions.store().prune_telegram_outbox(&now()).await {
                    Ok(removed) if removed > 0 => log::info!("清理 {removed} 条 Telegram outbox 记录"),
                    Ok(_) => {}
                    Err(err) => log::warn!("清理 Telegram outbox 失败: {err:#}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::PishPaths;
    use crate::store::Store;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct RecordingSender {
        sent: Mutex<Vec<(i64, String, Option<MessageId>)>>,
        fail_remaining: AtomicUsize,
    }

    impl RecordingSender {
        fn failing(times: usize) -> Self {
            Self {
                sent: Mutex::new(Vec::new()),
                fail_remaining: AtomicUsize::new(times),
            }
        }

        fn sent(&self) -> Vec<(i64, String, Option<MessageId>)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl TelegramSender for RecordingSender {
        fn send<'a>(
            &'a self,
            chat_id: i64,
            text: &'a str,
            reply_to: Option<MessageId>,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<i32>>> + Send + 'a>> {
            Box::pin(async move {
                if self.fail_remaining.load(Ordering::SeqCst) > 0 {
                    self.fail_remaining.fetch_sub(1, Ordering::SeqCst);
                    anyhow::bail!("telegram unavailable");
                }
                self.sent
                    .lock()
                    .unwrap()
                    .push((chat_id, text.to_string(), reply_to));
                Ok(Some(4242))
            })
        }
    }

    async fn test_store(name: &str) -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("pish-outbox-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = PishPaths {
            home: dir.to_path_buf(),
            config: dir.join("config.json"),
            db: dir.join("state.db"),
            lock: dir.join("pish.lock"),
            socket: dir.join("pish.sock"),
            logs: dir.join("logs"),
            memories: dir.join("memories"),
            skills: dir.join("skills"),
            attachments: dir.join("attachments"),
        };
        (Store::open(&paths).await.unwrap(), dir)
    }

    #[tokio::test]
    async fn telegram_outbox_retries_then_delivers() {
        let (store, dir) = test_store("retry").await;
        let sender = RecordingSender::failing(1);
        let row = store
            .enqueue_telegram_message(42, "hello", "final")
            .await
            .unwrap();
        assert!(!flush_one_with(&store, &row, &sender, None).await);

        let row = store.get_telegram_message(&row.id).await.unwrap().unwrap();
        assert_eq!(row.status, "pending");
        assert_eq!(row.attempts, 1);
        assert!(
            row.next_attempt_at > row.created_at,
            "retry must be scheduled in the future: {}",
            row.next_attempt_at
        );
        assert!(sender.sent().is_empty());

        assert!(flush_one_with(&store, &row, &sender, None).await);
        let row = store.get_telegram_message(&row.id).await.unwrap().unwrap();
        assert_eq!(row.status, "delivered");
        assert_eq!(row.telegram_message_id, Some(4242));
        assert_eq!(
            sender.sent(),
            vec![(42, "hello".to_string(), None)],
            "exactly one delivery"
        );

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn telegram_outbox_forwards_the_reply_anchor() {
        let (store, dir) = test_store("anchor").await;
        let sender = RecordingSender::default();

        let anchored = store
            .enqueue_telegram_message(42, "answer", "final")
            .await
            .unwrap();
        assert!(
            flush_one_with(&store, &anchored, &sender, Some(MessageId(77))).await,
            "the first delivery carries the anchor"
        );

        let plain = store
            .enqueue_telegram_message(42, "push", "final")
            .await
            .unwrap();
        assert!(flush_one_with(&store, &plain, &sender, None).await);

        let sent = sender.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], (42, "answer".to_string(), Some(MessageId(77))));
        assert_eq!(sent[1], (42, "push".to_string(), None));

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn telegram_outbox_claims_a_row_exactly_once() {
        let (store, dir) = test_store("claim").await;
        let row = store
            .enqueue_telegram_message(42, "one answer", "final")
            .await
            .unwrap();
        // Two workers race for the same row: exactly one may win, so the answer
        // is never delivered twice.
        let (first, second) = tokio::join!(
            store.claim_telegram_message(&row.id),
            store.claim_telegram_message(&row.id)
        );
        let winners = [first.unwrap(), second.unwrap()]
            .into_iter()
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1, "a row has exactly one sender");

        // A delivered row can never be flushed again, even with a fresh claim.
        // The winner left the row in `sending`; a restart requeues it.
        store
            .recover_sending_telegram_messages(&now())
            .await
            .unwrap();
        let sender = RecordingSender::default();
        let current = store.get_telegram_message(&row.id).await.unwrap().unwrap();
        assert!(flush_one_with(&store, &current, &sender, None).await);
        let delivered = store.get_telegram_message(&row.id).await.unwrap().unwrap();
        assert_eq!(delivered.status, "delivered");
        assert!(!flush_one_with(&store, &delivered, &sender, None).await);
        assert_eq!(sender.sent().len(), 1, "delivered exactly once");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn telegram_outbox_text_returns_delivered_body() {
        let (store, dir) = test_store("body").await;
        let row = store
            .enqueue_telegram_message(42, "表格原文", "final")
            .await
            .unwrap();
        // A pending row has no Telegram message id yet, so nothing resolves.
        assert_eq!(store.telegram_outbox_text(42, 777).await.unwrap(), None);

        store
            .mark_telegram_delivered(&row.id, Some(777))
            .await
            .unwrap();
        assert_eq!(
            store.telegram_outbox_text(42, 777).await.unwrap(),
            Some("表格原文".to_string())
        );
        assert_eq!(store.telegram_outbox_text(42, 778).await.unwrap(), None);
        // The id is only meaningful inside its chat.
        assert_eq!(store.telegram_outbox_text(43, 777).await.unwrap(), None);

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn telegram_outbox_abandons_after_three_failures() {
        let (store, dir) = test_store("abandon").await;
        let sender = RecordingSender::failing(3);
        let row = store
            .enqueue_telegram_message(42, "never", "final")
            .await
            .unwrap();
        for _ in 0..3 {
            // The send path uses the row it was handed, so re-read it: a stale
            // copy would retry with the original attempt count forever.
            let current = store.get_telegram_message(&row.id).await.unwrap().unwrap();
            assert!(!flush_one_with(&store, &current, &sender, None).await);
        }
        let row = store.get_telegram_message(&row.id).await.unwrap().unwrap();
        assert_eq!(row.status, "abandoned");
        assert_eq!(row.attempts, 3);
        assert!(row.last_error.is_some());
        assert!(sender.sent().is_empty());

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn telegram_outbox_recovery_requeues_with_prefix() {
        let (store, dir) = test_store("recover").await;
        let row = store
            .enqueue_telegram_message(42, "answer", "final")
            .await
            .unwrap();
        assert!(store.claim_telegram_message(&row.id).await.unwrap());
        let recovered = store
            .recover_sending_telegram_messages(&now())
            .await
            .unwrap();
        assert_eq!(recovered, 1);
        let row = store.get_telegram_message(&row.id).await.unwrap().unwrap();
        assert_eq!(row.status, "pending");
        assert_eq!(row.recovered, 1);

        let sender = RecordingSender::default();
        assert!(flush_one_with(&store, &row, &sender, None).await);
        let sent = sender.sent();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].1.starts_with(RECOVERED_PREFIX), "{}", sent[0].1);
        assert!(sent[0].1.ends_with("answer"));

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn telegram_outbox_flushes_only_due_messages() {
        let (store, dir) = test_store("due").await;
        let first = store
            .enqueue_telegram_message(42, "first", "final")
            .await
            .unwrap();
        let second = store
            .enqueue_telegram_message(42, "second", "final")
            .await
            .unwrap();
        store
            .mark_telegram_retry(&second.id, &retry_at(3600), "later")
            .await
            .unwrap();

        let sender = RecordingSender::default();
        assert_eq!(flush_due_with(&store, &sender).await, 1);
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(sender.sent()[0].1, "first");
        assert_eq!(
            sender.sent()[0].2,
            None,
            "the retry worker never has a trigger to anchor to"
        );
        let first = store
            .get_telegram_message(&first.id)
            .await
            .unwrap()
            .unwrap();
        let second = store
            .get_telegram_message(&second.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.status, "delivered");
        assert_eq!(second.status, "pending");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn telegram_outbox_retry_delay_honours_retry_after() {
        assert_eq!(retry_delay("Retry after 90s", 1), 90);
        assert_eq!(retry_delay("flood control", 1), 30);
        assert_eq!(retry_delay("flood control", 2), 120);
        assert_eq!(retry_delay("Retry after 1s", 1), 30);
        assert_eq!(retry_delay("Retry after 9000s", 2), 3600);
    }
}
