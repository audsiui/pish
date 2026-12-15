use super::gate::CompactionGate;
use super::*;

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    /// B01: an explicit request always runs, whatever the threshold says.
    #[test]
    fn force_bypasses_every_gate(
        cooldown in any::<bool>(),
        ineffective in 0u32..5,
        attempt in 0u32..5,
        max_attempts in 0u32..5,
        tokens in 0usize..200_000,
        threshold in 0usize..200_000,
    ) {
        prop_assert_eq!(
            compaction_gate(true, cooldown, ineffective, attempt, max_attempts, tokens, threshold),
            CompactionGate::Go { probe: false }
        );
    }

    /// B07: without force, a cooldown, the attempt limit, or a prompt under
    /// the threshold all skip — and the threshold is not a superset of the rest.
    #[test]
    fn gates_skip_in_order(
        cooldown in any::<bool>(),
        attempt in 0u32..5,
        max_attempts in 0u32..5,
        tokens in 0usize..200_000,
        threshold in 0usize..200_000,
    ) {
        let gate = compaction_gate(false, cooldown, 0, attempt, max_attempts, tokens, threshold);
        if cooldown {
            prop_assert_eq!(gate, CompactionGate::Skip("cooldown"));
        } else if attempt >= max_attempts {
            prop_assert_eq!(gate, CompactionGate::Skip("limit"));
        } else if tokens <= threshold {
            prop_assert_eq!(gate, CompactionGate::Skip("below_threshold"));
        } else {
            prop_assert_eq!(gate, CompactionGate::Go { probe: false });
        }
    }

    /// Two ineffective summaries leave the probe armed; only one probe runs
    /// per expired cooldown.
    #[test]
    fn two_ineffective_summaries_arm_one_probe(ineffective in 2u32..8) {
        prop_assert_eq!(
            compaction_gate(false, false, ineffective, 0, 3, 10_000, 1_000),
            CompactionGate::Go { probe: true }
        );
        let below = ineffective.saturating_sub(1);
        prop_assert_eq!(
            compaction_gate(false, false, below, 0, 3, 10_000, 1_000),
            CompactionGate::Go { probe: below >= 2 }
        );
    }

}
