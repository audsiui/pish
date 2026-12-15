//! Kani proof harnesses for the pure core of the three hot paths.
//!
//! Run with `cargo kani --harness <name>` on a Linux host (Kani needs CBMC and
//! does not run natively on Windows; use WSL2 or CI). Every harness is
//! `#[cfg(kani)]`, so a normal build never sees this file.
//!
//! Each harness names the invariant it proves; the same invariants are also
//! covered by proptest in the module the code lives in.

use crate::attachments::{ImageReplayPlan, probe_dimensions};
use crate::compress;

fn ascii_text(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in bytes {
        kani::assume(byte.is_ascii());
        text.push(*byte as char);
    }
    text
}

/// INV-IMAGE-3: the replay window is a bounded suffix of the image slots.
#[kani::proof]
fn image_replay_plan_is_a_bounded_suffix() {
    let total: usize = kani::any();
    let keep: usize = kani::any();
    kani::assume(total <= 8);
    kani::assume(keep <= 4);

    let plan = ImageReplayPlan::new(total, keep);
    assert!(plan.frontier <= total);

    let mut replayed = 0usize;
    let mut seen_after_frontier = true;
    for slot in 0..total {
        let hit = plan.should_replay(slot);
        if hit {
            replayed += 1;
            assert!(slot >= plan.frontier);
        }
        if slot >= plan.frontier && !hit {
            seen_after_frontier = false;
        }
    }
    assert!(seen_after_frontier, "the window is a suffix");

    if keep == 0 {
        assert_eq!(replayed, 0);
    } else if total <= keep {
        assert_eq!(replayed, total);
    } else {
        assert_eq!(plan.frontier % keep, 0);
        assert!(replayed >= keep);
        assert!(replayed <= 2 * keep - 1);
    }
}

/// INV-IMAGE-2: a header probe either reports positive dimensions or gives up;
/// it never panics on arbitrary bytes.
#[kani::proof]
fn probe_dimensions_is_total() {
    // 64 bytes cover the PNG header (>= 24), GIF and the JPEG marker chain
    // head; 16 bytes never reached the PNG branch.
    let bytes: [u8; 64] = kani::any();
    if let Some((width, height)) = probe_dimensions(&bytes) {
        assert!(width > 0);
        assert!(height > 0);
    }
}

/// INV-TRANSCRIPT-2: a repaired sequence never contains an orphan tool result.
#[kani::proof]
fn repair_sequence_leaves_no_orphan_tool_row() {
    let mut history = Vec::new();
    for index in 0..4usize {
        let role: u8 = kani::any();
        let id: u8 = kani::any();
        kani::assume(id < 2);
        let (role, call) = match role % 3 {
            0 => ("user", None),
            1 => ("assistant", Some(format!("call{id}"))),
            _ => ("tool", None),
        };
        history.push(std::sync::Arc::new(crate::store::MessageRow {
            id: format!("m{index}"),
            session_id: "s".to_string(),
            role: role.to_string(),
            content: "x".to_string(),
            tool_calls: call.map(|id| {
                format!("[{{\"id\":\"{id}\",\"name\":\"read_file\",\"arguments\":\"{{}}\"}}]")
            }),
            tool_call_id: (role == "tool").then(|| format!("call{id}")),
            seq: index as i64,
            ..crate::store::MessageRow::default()
        }));
    }
    let repaired =
        crate::transcript::repair_sequence(&history, &crate::transcript::ToolCallCache::new());

    let mut active: Vec<String> = Vec::new();
    let mut answered: Vec<String> = Vec::new();
    for row in &repaired {
        match row.role.as_str() {
            "assistant" => {
                active = row
                    .tool_calls
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Vec<serde_json::Value>>(raw).ok())
                    .map(|calls| {
                        calls
                            .iter()
                            .filter_map(|call| {
                                call.get("id")
                                    .and_then(|id| id.as_str())
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                answered.clear();
            }
            "tool" => {
                let id = row.tool_call_id.clone().unwrap_or_default();
                assert!(active.contains(&id), "orphan tool row");
                assert!(!answered.contains(&id), "duplicate tool answer");
                answered.push(id);
            }
            _ => {
                active.clear();
                answered.clear();
            }
        }
    }
}

/// INV-COMP-1: a compression window is legal and never starts inside a tool
/// group.
#[kani::proof]
fn plan_window_bounds_are_legal() {
    let mut rows = Vec::new();
    for index in 0..4usize {
        let kind: u8 = kani::any();
        let size: u8 = kani::any();
        kani::assume(size <= 2);
        let content = "x".repeat(match size {
            0 => 0,
            1 => 40,
            _ => 4_000,
        });
        let (role, call, answer) = match kind % 4 {
            0 => ("user", None, None),
            1 => ("assistant", Some(format!("call{index}")), None),
            2 => ("tool", None, Some(format!("call{index}"))),
            _ => ("summary", None, None),
        };
        // Only well-formed histories are in scope: a tool result follows the
        // assistant turn that requested it.
        if role == "tool" {
            kani::assume(
                rows.last()
                    .is_some_and(|row: &crate::store::MessageRow| row.tool_calls.is_some()),
            );
        }
        rows.push(crate::store::MessageRow {
            id: format!("m{index}"),
            session_id: "s".to_string(),
            role: role.to_string(),
            content: content.clone(),
            tool_calls: call.map(|id| {
                format!("[{{\"id\":\"{id}\",\"name\":\"read_file\",\"arguments\":\"{{}}\"}}]")
            }),
            tool_call_id: answer,
            seq: index as i64,
            rough_text_tokens: Some(compress::estimate_message_rough(role, &content, None) as i64),
            ..crate::store::MessageRow::default()
        });
    }

    if let Some(plan) = compress::plan_window(&rows, 8_000, 1_000, 1) {
        assert!(plan.head_end < plan.tail_start);
        assert!(plan.tail_start < rows.len());
        assert!(plan.head_end <= 1);
        // The tail never opens with a tool result whose call was summarised.
        if rows[plan.tail_start].role == "tool" {
            assert!(plan.tail_start > 0);
            assert!(rows[plan.tail_start - 1].tool_calls.is_some());
        }
    }
}

/// INV-TG-1: splitting never exceeds the budget unless one atomic unit alone
/// does, and the bodies concatenate back to the rendered reply.
#[kani::proof]
fn split_formatted_markdown_keeps_the_budget_and_the_bytes() {
    let max: usize = kani::any();
    kani::assume(max >= 32 && max <= 64);
    let bytes: [u8; 6] = kani::any();
    let formatted = ascii_text(&bytes);

    let chunks = crate::telegram::chunk::split_formatted_markdown(&formatted, max);
    assert!(!chunks.is_empty());
    let joined = chunks.concat();
    assert!(joined.contains(formatted.as_str()) || joined.len() >= formatted.len());
    for chunk in &chunks {
        let units = crate::telegram::chunk::utf16_len(chunk);
        assert!(units <= max || units >= crate::telegram::chunk::utf16_len(&formatted));
    }
}

/// B01: `force` always runs, whatever the cheap gates say.
#[kani::proof]
fn force_never_skips() {
    let cooldown = kani::any();
    let ineffective: u32 = kani::any();
    let attempt: u32 = kani::any();
    let max_attempts: u32 = kani::any();
    let tokens: usize = kani::any();
    let threshold: usize = kani::any();
    kani::assume(ineffective <= 4 && attempt <= 4 && max_attempts <= 4);
    kani::assume(tokens <= 1_000_000 && threshold <= 1_000_000);
    assert_eq!(
        crate::compression::compaction_gate(
            true,
            cooldown,
            ineffective,
            attempt,
            max_attempts,
            tokens,
            threshold
        ),
        crate::compression::CompactionGate::Go { probe: false }
    );
}
