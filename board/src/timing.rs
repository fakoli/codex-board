use serde_json::{Value, json};
use std::{io::Write, time::Duration};

pub const TARGET_MS: u64 = 100;
pub const PROGRESS_MS: u64 = 5000;

/// Nearest-rank latency summaries for a single stage, in milliseconds.
pub fn summary(samples: &[f64]) -> Value {
    let count = samples.len();
    let mut sorted = samples.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    let percentile =
        |percent: usize| (count > 0).then(|| sorted[(percent * count).div_ceil(100) - 1]);
    json!({
        "count": count,
        "p50_ms": percentile(50),
        "p95_ms": percentile(95),
        "max_ms": sorted.last(),
        "misses": samples.iter().filter(|&&sample| sample > TARGET_MS as f64).count(),
    })
}

pub fn flag_slow(stage: &str, elapsed: Duration) -> bool {
    let slow = elapsed > Duration::from_millis(TARGET_MS);
    if slow {
        // A closed diagnostic stream must not interrupt active work.
        let _ = writeln!(
            std::io::stderr(),
            "Slow Board reply at {stage} ({elapsed:?}, target {TARGET_MS}ms)"
        );
    }
    slow
}

pub fn automatic(stage: &str) -> bool {
    matches!(stage, "board_post" | "board_inbox" | "anvil_packet")
}

/// An intentional wait, model turn or external check is never a Board reply.
/// Keep the installed CLI process measurements separate from in-session IPC.
pub fn report(cli_ms: &[f64], sessions: &[Value]) -> Value {
    let mut warm = Vec::new();
    let mut stages = std::collections::BTreeMap::<&str, Vec<f64>>::new();
    for timings in sessions.iter().filter_map(Value::as_object) {
        for (stage, values) in timings {
            let Some(samples) = values.as_array() else {
                continue;
            };
            for sample in samples.iter().filter_map(Value::as_f64) {
                if automatic(stage) {
                    warm.push(sample);
                }
                stages.entry(stage).or_default().push(sample);
            }
        }
    }
    let breakdown: serde_json::Map<_, _> = stages
        .into_iter()
        .map(|(name, samples)| {
            let mut info = summary(&samples);
            if !automatic(name)
                && let Some(fields) = info.as_object_mut()
            {
                fields.remove("misses");
            }
            (name.to_owned(), info)
        })
        .collect();
    json!({"target_ms":TARGET_MS, "progress_ms":PROGRESS_MS, "cli":summary(cli_ms),
           "warm":summary(&warm), "stages":breakdown})
}
