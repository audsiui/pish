use super::*;
use crate::paths::PishPaths;

use crate::reasoning::ReasoningCarrier;
use std::path::Path;

fn test_paths(dir: &Path) -> PishPaths {
    PishPaths {
        home: dir.to_path_buf(),
        config: dir.join("config.json"),
        db: dir.join("state.db"),
        lock: dir.join("pish.lock"),
        socket: dir.join("pish.sock"),
        logs: dir.join("logs"),
        memories: dir.join("memories"),
        skills: dir.join("skills"),
        attachments: dir.join("attachments"),
    }
}

#[tokio::test]
async fn reasoning_carrier_round_trips_and_legacy_rows_stay_null() {
    let dir = std::env::temp_dir().join(format!("pish-store-carrier-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    let store = Store::open(&paths).await.unwrap();
    store
        .create_session("s1", "Carrier", "mock", "system")
        .await
        .unwrap();

    let insert = |id: &'static str, carrier: Option<ReasoningCarrier>| {
        let store = store.clone();
        async move {
            store
                .insert_message_with_meta(
                    id,
                    "s1",
                    NewMessage {
                        role: "assistant",
                        content: "answer",
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                    MessageMeta {
                        reasoning_content: Some("because".to_string()),
                        reasoning_carrier: carrier,
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
        }
    };
    insert("m1", Some(ReasoningCarrier::Reasoning)).await;
    insert("m2", Some(ReasoningCarrier::Content)).await;
    insert("m3", None).await;

    let rows = store.load_messages("s1").await.unwrap();
    assert_eq!(rows[0].reasoning_carrier.as_deref(), Some("reasoning"));
    assert_eq!(
        rows[1].reasoning_carrier.as_deref(),
        Some("reasoning_content")
    );
    assert_eq!(
        rows[2].reasoning_carrier, None,
        "a pre-migration row keeps the legacy default"
    );

    // The other single-row read paths must carry the column too.
    let by_id = store.load_message_by_id("m1").await.unwrap().unwrap();
    assert_eq!(by_id.reasoning_carrier.as_deref(), Some("reasoning"));
    let around = store.load_messages_around("s1", "m2", 1).await.unwrap();
    assert!(
        around
            .iter()
            .any(|row| row.reasoning_carrier.as_deref() == Some("reasoning_content")),
        "{around:?}"
    );
    let before = store.load_messages_before("s1", 3, 10).await.unwrap();
    assert!(
        before
            .iter()
            .any(|row| row.reasoning_carrier.as_deref() == Some("reasoning")),
        "{before:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}
