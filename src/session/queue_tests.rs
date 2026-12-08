use crate::turn::TurnEvents;
use crate::turn::TurnInput;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::*;
use crate::turn_loop::test_support::{harness, spawn};

fn prompt(kind: PromptKind, text: &str, events: &TurnEvents) -> QueuedPrompt {
    QueuedPrompt {
        admission_id: Uuid::new_v4().to_string(),
        turn_id: Uuid::new_v4().to_string(),
        input: TurnInput::text(text),
        kind,
        created_at: chrono::Utc::now().to_rfc3339(),
        cancel: CancellationToken::new(),
        events: events.clone(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_front_notice_preserves_order() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let (events, _rx) = crate::turn::turn_events();
    assert!(matches!(
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::User, "blocker", &events),
                QueuePlacement::Back,
                32
            )
            .unwrap(),
        StartOutcome::Started(_)
    ));
    harness
        .session
        .begin_or_enqueue(
            prompt(PromptKind::User, "user-1", &events),
            QueuePlacement::Back,
            32,
        )
        .unwrap();
    harness
        .session
        .begin_or_enqueue(
            prompt(PromptKind::Notice, "notice-1", &events),
            QueuePlacement::FrontNotice,
            32,
        )
        .unwrap();
    harness
        .session
        .begin_or_enqueue(
            prompt(PromptKind::Notice, "notice-2", &events),
            QueuePlacement::FrontNotice,
            32,
        )
        .unwrap();
    let items = harness.session.queue_snapshot();
    let kinds = items
        .iter()
        .map(|item| item.kind.as_str())
        .collect::<Vec<_>>();
    let previews = items
        .iter()
        .map(|item| item.text_preview.as_str())
        .collect::<Vec<_>>();
    assert_eq!(kinds, vec!["notice", "notice", "user"], "{items:?}");
    assert_eq!(previews, vec!["notice-1", "notice-2", "user-1"]);
    assert_eq!(items[0].position, 1);
    assert_eq!(items[2].position, 3);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_cap_rejects_33rd_user() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let (events, _rx) = crate::turn::turn_events();
    harness
        .session
        .begin_or_enqueue(
            prompt(PromptKind::User, "blocker", &events),
            QueuePlacement::Back,
            32,
        )
        .unwrap();
    for index in 0..32 {
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::User, &format!("user-{index}"), &events),
                QueuePlacement::Back,
                32,
            )
            .unwrap();
    }
    let rejected = harness.session.begin_or_enqueue(
        prompt(PromptKind::User, "user-32", &events),
        QueuePlacement::Back,
        32,
    );
    assert!(
        matches!(rejected, Err(ref err) if err.contains("队列已满（最多 32 条）")),
        "{rejected:?}"
    );
    assert_eq!(harness.session.queued_len(), 32);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_cap_allows_notice() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let (events, _rx) = crate::turn::turn_events();
    harness
        .session
        .begin_or_enqueue(
            prompt(PromptKind::User, "blocker", &events),
            QueuePlacement::Back,
            1,
        )
        .unwrap();
    harness
        .session
        .begin_or_enqueue(
            prompt(PromptKind::User, "user-0", &events),
            QueuePlacement::Back,
            1,
        )
        .unwrap();
    let rejected = harness.session.begin_or_enqueue(
        prompt(PromptKind::User, "user-1", &events),
        QueuePlacement::Back,
        1,
    );
    assert!(rejected.is_err());
    harness
        .session
        .begin_or_enqueue(
            prompt(PromptKind::Notice, "notice", &events),
            QueuePlacement::FrontNotice,
            1,
        )
        .unwrap();
    let items = harness.session.queue_snapshot();
    assert_eq!(items[0].kind, "notice");
    harness.cleanup();
}
