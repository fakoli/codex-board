//! Read-only projections for one pinned run. Never send an entire record to the browser.
use super::*;
use crate::{anvil::valid_commit, journal::attempt_label};

impl Board {
    pub(crate) fn watching(root: &Path, repo: &Path, expected: &str) -> Result<Self> {
        let board = Self::bound(root, repo, expected)?;
        ensure!(!board.run.closed, "Run ended");
        Ok(board)
    }

    pub(crate) fn viewer_directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn viewer_header(&self) -> Value {
        json!({"plans":self.run.plans,"paused":self.run.paused})
    }

    pub(crate) fn viewer_tasks(&self) -> Result<Value> {
        let anvil = anvil_with_identity(&self.run)?;
        let view = scheduler::schedule(
            &anvil,
            &self.run.plans,
            self.run.jobs,
            &[],
            &[],
            self.run.cursor.as_deref(),
        )?;
        ensure!(contract(&view)? == self.run.contract, "Plan changed");
        let base = text(&view, "base")?;
        let mut rows = Vec::new();
        for task in tasks(&view)? {
            let integrated = if task["status"] == "done" {
                let checked = anvil.show(text(task, "task_id")?)?;
                checked["checked_commit"]
                    .as_str()
                    .filter(|commit| {
                        valid_commit(commit)
                            && files::git(&self.run.repo, &["cat-file", "-e", commit]).is_ok()
                    })
                    .map(|commit| scheduler::contains(&self.run.repo, base, commit))
            } else {
                None
            };
            rows.push(task_row(task, integrated)?);
        }
        Ok(json!({"rows":rows}))
    }

    pub(crate) fn viewer_workers(&self) -> Result<Value> {
        let mut rows = Vec::new();
        for task in self.run.attempts.keys() {
            let record = self.record(task)?;
            let name = text(&record, "name")?;
            let phase = text(&record, "phase")?;
            let activity = match phase {
                "working" | "waiting" | "parked" | "verifying" => self.activity(&record)?,
                _ => Self::phase_progress(&record),
            };
            // The verifier can be active while its author's slot is idle or already reassigned.
            let mut slot = Value::Null;
            if self
                .run
                .slots
                .as_ref()
                .and_then(|slots| slots.get(name))
                .map(String::as_str)
                == record["attempt"].as_str()
            {
                let state = self.slot(name)?;
                if state["scope"] == record["scope"]
                    && state["session_id"] != record["previous_session"]
                {
                    slot = state["status"].clone();
                }
            }
            rows.push(worker_row(&record, &activity, &slot)?);
        }
        Ok(json!({"rows":rows}))
    }
}

fn task_row(task: &Value, integrated: Option<bool>) -> Result<Value> {
    let status = text(task, "status")?;
    let blockers: BTreeSet<_> = task["blockers"]
        .as_array()
        .context("Missing blockers")?
        .iter()
        .filter_map(Value::as_str)
        .filter(|reason| *reason != status)
        .collect();
    let next = match integrated {
        Some(true) => "complete",
        Some(false) => "integrate",
        None if status == "claimed" && blockers.is_empty() => "wait",
        None => text(task, "next_step")?,
    };
    Ok(json!({
        "task_id":task["task_id"],"prd_id":task["prd_id"],"title":task["title"].as_str(),
        "status":status, "dependencies":task["depends_on"], "blockers":blockers,
        "next_step":next,"integrated":integrated
    }))
}

fn worker_row(record: &Value, activity: &Value, slot: &Value) -> Result<Value> {
    let author = text(record, "name")?;
    profiles::worker_name(author)?;
    let mut row = json!({
        "name":author,"task_id":record["task_id"],"attempt":attempt_label(attempt_id(record)?),
        "phase":text(record, "phase")?,"stage":activity["stage"].as_str(),
        "status":activity["status"].as_str(),"slot":slot.as_str(),
        "delayed":activity["delayed"].as_bool(), "submitted":record["submission"]["commit"].is_string()
    });
    for key in [
        "elapsed_ms",
        "stage_elapsed_ms",
        "heartbeat_age_ms",
        "activity_age_ms",
    ] {
        row[key] = json!(activity[key].as_u64());
    }
    Ok(row)
}

#[test]
fn viewer_distinguishes_anvil_progress_from_activity() -> Result<()> {
    let task = json!({"task_id":"api:T001","prd_id":"api","title":"Return project totals","status":"claimed",
        "depends_on":[],"blockers":["claimed","claimed"],"next_step":"inspect","active_claim_id":"private"});
    let active = task_row(&task, None)?;
    assert_eq!(active["blockers"], json!([]));
    assert_eq!(active["next_step"], "wait");
    assert!(active["integrated"].is_null());
    assert!(active.get("active_claim_id").is_none());
    let mut dependent = json!({"task_id":"ui:T001","prd_id":"ui","status":"ready","depends_on":["api:T001"],
        "blockers":["api:T001"],"next_step":"inspect"});
    let waiting = task_row(&dependent, None)?;
    assert_eq!(waiting["dependencies"], waiting["blockers"]);
    dependent["status"] = json!("done");
    for (proof, next) in [
        (None, "inspect"),
        (Some(false), "integrate"),
        (Some(true), "complete"),
    ] {
        assert_eq!(task_row(&dependent, proof)?["next_step"], next);
    }
    let record = json!({"task_id":"api:T001","name":"atlas","phase":"verifying",
        "attempt":"0123456789abcdef0123456789abcdef","error":"private","summary":"private"});
    let activity = json!({"stage":"model","status":"busy","heartbeat_age_ms":50,"activity_age_ms":1200,
        "session_id":"private","request_id":"private","prompt":"private","error":"private","raw":"private"});
    let worker = worker_row(&record, &activity, &json!("idle"))?;
    assert_eq!(worker["phase"], "verifying");
    assert_eq!(worker["slot"], "idle");
    assert_eq!(worker["heartbeat_age_ms"], 50);
    assert_eq!(worker["activity_age_ms"], 1200);
    assert_ne!(worker["attempt"], record["attempt"]);
    assert!(worker["elapsed_ms"].is_null());
    assert!(!worker.to_string().contains("private"));
    Ok(())
}
