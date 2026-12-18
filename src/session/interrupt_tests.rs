use tokio_util::sync::CancellationToken;

use super::*;
use crate::turn::TurnInput;
use crate::turn_loop::test_support::{harness, spawn};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_stale_turn_does_not_cancel_current() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let cancel = CancellationToken::new();
    let (events, _rx) = crate::turn::turn_events();
    harness
        .session
        .register_turn("turn-b", None, events, cancel.clone());
    let outcome = harness.session.interrupt(Some("turn-a"));
    assert!(
        matches!(
            outcome,
            InterruptOutcome::Stale { ref current_turn_id } if current_turn_id == "turn-b"
        ),
        "{outcome:?}"
    );
    assert!(
        !cancel.is_cancelled(),
        "a stale stop must not kill the newer turn"
    );
    assert_eq!(harness.session.active_turn_id().as_deref(), Some("turn-b"));
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_inserts_a_user_row_after_an_assistant_row() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .push_message(&store, "user", "hello")
        .await
        .unwrap();
    harness
        .session
        .push_message(&store, "assistant", "working")
        .await
        .unwrap();
    assert_eq!(harness.session.queue_steering("use the other file"), 1);
    assert_eq!(
        harness.session.messages_snapshot().len(),
        2,
        "queued steering must not mutate history before a safe boundary"
    );
    harness
        .session
        .drain_steering(&store, &harness.state.paths, "turn")
        .await
        .unwrap();
    let messages = harness.session.messages_snapshot();
    assert_eq!(messages.last().unwrap().role, "user");
    assert!(
        messages
            .last()
            .unwrap()
            .content
            .contains("[Steering instruction]")
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_closes_an_open_user_turn_with_a_checkpoint() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .push_message(&store, "user", "hello")
        .await
        .unwrap();
    assert_eq!(harness.session.queue_steering("use the other file"), 1);
    assert_eq!(
        harness
            .session
            .drain_steering(&store, &harness.state.paths, "turn")
            .await
            .unwrap()
            .len(),
        1
    );
    let messages = harness.session.messages_snapshot();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert_eq!(messages[1].role, "assistant");
    assert_eq!(messages[1].content, "[Steering checkpoint]");
    assert_eq!(messages[2].role, "user");
    assert!(
        messages[2]
            .content
            .contains("[Steering instruction]\nuse the other file")
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_steer_delivery_cleans_saved_images() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    let (events, _rx) = crate::turn::turn_events();
    assert!(matches!(
        harness
            .session
            .begin_or_enqueue(
                QueuedPrompt {
                    admission_id: uuid::Uuid::new_v4().to_string(),
                    turn_id: uuid::Uuid::new_v4().to_string(),
                    input: TurnInput::text("blocker"),
                    kind: PromptKind::User,
                    created_at: crate::store::now(),
                    cancel: CancellationToken::new(),
                    events,
                    from_steer: false,
                },
                QueuePlacement::Back,
                8,
            )
            .unwrap(),
        StartOutcome::Started(_)
    ));
    let (admission, _) = store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: "steer-cancel-img",
            session_id: &harness.session.id,
            submission_id: "sub-steer-cancel-img",
            text: "image steer",
            origin: None,
            kind: "user",
            delivery: "steer",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    let mut pixels = image::RgbaImage::new(2, 2);
    for (x, y, pixel) in pixels.enumerate_pixels_mut() {
        *pixel = image::Rgba([(x * 80) as u8, (y * 80) as u8, 10, 255]);
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(pixels)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let item = SteerItem::new(
        Some(admission.id.clone()),
        TurnInput {
            images: vec![crate::turn::ImageData {
                mime: "image/png".to_string(),
                data: png.into_inner(),
            }],
            ..TurnInput::text("image steer")
        },
        PromptKind::User,
        crate::store::now(),
    );
    assert!(
        harness
            .session
            .try_enqueue_steer(item, 8)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .cancel_admission(&admission.id, "user cancelled")
            .await
            .unwrap()
    );
    let inserted = harness
        .session
        .drain_steering(&store, &harness.state.paths, "turn")
        .await
        .unwrap();
    assert!(inserted.is_empty());
    let images_dir = harness
        .state
        .paths
        .attachments
        .join(&harness.session.id)
        .join("images");
    let files = std::fs::read_dir(&images_dir)
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    assert_eq!(files, 0, "rolled-back steer must not leave image files");
    let messages = harness.session.messages_snapshot();
    assert!(
        messages
            .iter()
            .all(|message| !message.content.contains("image steer")),
        "cancelled steer row must not be inserted"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_cancels_a_detached_review_when_idle() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let cancel = CancellationToken::new();
    let run = ReviewRun::new("review-1".to_string(), cancel.clone());
    assert!(harness.session.install_review(run.clone()));

    let outcome = harness.session.interrupt(Some("turn-x"));
    assert!(
        matches!(
            outcome,
            InterruptOutcome::ReviewCancelled { ref review_id } if review_id == "review-1"
        ),
        "{outcome:?}"
    );
    assert!(cancel.is_cancelled());
    assert!(!harness.session.is_busy());
    assert!(matches!(
        harness.session.interrupt(None),
        InterruptOutcome::NotRunning
    ));

    harness.session.finish_review("review-1");
    assert!(!harness.session.review_running());
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_install_is_exclusive_and_cleanup_is_identity_scoped() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let first = ReviewRun::new("first".to_string(), CancellationToken::new());
    assert!(harness.session.install_review(first.clone()));
    assert!(!harness.session.install_review(ReviewRun::new(
        "second".to_string(),
        CancellationToken::new()
    )));

    harness.session.finish_review("second");
    assert!(
        harness.session.review_running(),
        "a late guard must not clear a newer review"
    );
    harness.session.finish_review("first");
    assert!(!harness.session.review_running());
    assert!(harness.session.mark_deleted_if_idle());
    assert!(
        !harness.session.install_review(ReviewRun::new(
            "after-delete".to_string(),
            CancellationToken::new()
        )),
        "a deleted session must not accept a review"
    );
    harness.session.restore_after_failed_delete();
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_cadence_stays_pending_until_reset() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    assert!(!harness.session.tick_memory_review(2));
    assert!(harness.session.tick_memory_review(2));
    assert!(
        harness.session.tick_memory_review(2),
        "a due counter must stay due until the review resets it"
    );
    assert!(harness.session.review_counters().0 >= 2);
    harness.session.reset_memory_review();
    assert!(!harness.session.tick_memory_review(2));

    assert!(!harness.session.add_skill_iterations(1, 2));
    assert!(harness.session.add_skill_iterations(1, 2));
    assert!(
        harness.session.add_skill_iterations(0, 2),
        "a due skill counter must stay due even with no new tool iterations"
    );
    harness.session.reset_skill_iterations();
    assert!(!harness.session.add_skill_iterations(1, 2));
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_cancels_a_detached_review_before_removing_the_session() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let cancel = CancellationToken::new();
    let run = ReviewRun::new("review-delete".to_string(), cancel.clone());
    assert!(harness.session.install_review(run));

    let session = harness.session.clone();
    tokio::spawn(async move {
        cancel.cancelled().await;
        session.finish_review("review-delete");
    });

    let result = harness.state.sessions.delete(&harness.session.id).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(!harness.session.review_running());
    harness.cleanup();
}
