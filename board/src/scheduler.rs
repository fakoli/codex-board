//! A scheduling pass only offers work. State-RS arbitrates the subsequent claim.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::anvil::{Anvil, task_plan, valid_commit};
use crate::files::git;

const BASE_DIFF: &str = "The claimed worktree differs from the offer. Reconcile before editing.";

pub fn contains(repo: &Path, base: &str, commit: &str) -> bool {
    if !valid_commit(base) || !valid_commit(commit) {
        return false;
    }
    git(repo, &["merge-base", "--is-ancestor", commit, base]).is_ok()
}

pub fn require_base(offer: &Value, lease: &Value) -> Result<()> {
    let tree = Path::new(lease["worktree_path"].as_str().context(BASE_DIFF)?);
    let base = offer["base"].as_str().context(BASE_DIFF)?;
    let start = lease["start_sha"].as_str().context(BASE_DIFF)?;
    let claim = &lease["claim"];
    let branch = claim["branch"].as_str().context(BASE_DIFF)?;
    let commits = offer["prerequisite_commits"]
        .as_object()
        .context(BASE_DIFF)?;
    ensure!(
        valid_commit(base)
            && valid_commit(start)
            && offer["task_id"].is_string()
            && claim["task_id"] == offer["task_id"]
            && offer["revision"].is_u64()
            && offer["task_revision"].is_u64()
            && offer["source_sha256"].is_string()
            && offer["checks"].is_array()
            && lease["checks"] == offer["checks"]
            && strings(&offer["depends_on"])?
                .into_iter()
                .all(|id| commits.contains_key(id))
            && strings(&offer["prerequisites"])?
                .into_iter()
                .all(|name| commits
                    .keys()
                    .any(|key| task_plan(key).is_ok_and(|plan| plan == name)))
            && ["revision", "task_revision", "source_sha256"]
                .iter()
                .all(|k| lease[*k] == offer[*k])
            && lease["base_sha"] == base
            && claim["git_context"]["start_sha"] == start
            && claim["git_context"]["base_sha"] == base
            && claim["git_context"]["worktree_root"] == lease["worktree_path"]
            && !branch.is_empty()
            && git(tree, &["branch", "--show-current"])? == branch
            && git(tree, &["rev-parse", "HEAD"])? == start
            && commits.iter().all(|(id, tip)| task_plan(id).is_ok()
                && tip.as_str().is_some_and(|tip| contains(tree, base, tip))),
        BASE_DIFF
    );

    // With a checked dependency pending publication, State-RS can start at
    // the dependency tip even when it advertises a newer merged default base.
    if start != base {
        let dependency = commits
            .iter()
            .find(|(_, tip)| *tip == start)
            .map(|(task, _)| task)
            .context(BASE_DIFF)?;
        let worktrees = git(tree, &["worktree", "list", "--porcelain", "-z"])?;
        let primary = worktrees
            .split('\0')
            .next()
            .and_then(|line| line.strip_prefix("worktree "))
            .context(BASE_DIFF)?;
        let anvil = Anvil::new(Path::new(primary))?;
        let checked = anvil.show(dependency)?;
        ensure!(
            checked["status"] == "done" && checked["checked_commit"] == start,
            BASE_DIFF
        );
        let live = anvil.current(lease)?;
        ensure!(
            live["head_commit"] == start
                && git(
                    tree,
                    &[
                        "status",
                        "--porcelain",
                        "--untracked-files=all",
                        "--ignored"
                    ]
                )?
                .is_empty(),
            BASE_DIFF
        );
        git(tree, &["merge", "--ff-only", "--no-overwrite-ignore", base])?;
        ensure!(anvil.current(lease)?["head_commit"] == base, BASE_DIFF);
    }
    Ok(())
}

pub fn schedule(
    anvil: &Anvil,
    plans: &[String],
    limit: usize,
    occupied: &[String],
    refused: &[String],
    after: Option<&str>,
) -> Result<Value> {
    ensure!(limit > 0, "Limit must be a positive integer");
    let cursor = match after {
        None => 0,
        Some(name) => {
            plans
                .iter()
                .position(|plan| plan == name)
                .context("Choose a cursor from this selection")?
                + 1
        }
    };
    let mut rows = anvil.preview(plans)?;
    let mut selected = HashMap::new();
    for row in &rows {
        ensure!(
            selected
                .insert(task_id(row)?.to_owned(), Scope::parse(row)?)
                .is_none(),
            "Unexpected duplicate task in this run"
        );
    }
    ensure!(
        occupied
            .iter()
            .chain(refused)
            .all(|id| selected.contains_key(id)),
        "Unexpected task in this run"
    );
    let base = git(&anvil.repo, &["rev-parse", "--verify", "HEAD"])?;
    let mut reserved = BTreeMap::new();
    for task in anvil.status()?["tasks"]
        .as_array()
        .context("Invalid Anvil status")?
    {
        if !task["active_claim_id"].is_null() {
            reserved.insert(task_id(task)?.to_owned(), Scope::parse(task)?);
        }
    }
    // Cache prerequisite evidence only for this pass. Unselected plans are read-only.
    let mut plan_cache = HashMap::new();
    for row in &rows {
        let plan = row["prd_id"].as_str().context("Invalid task plan")?;
        plan_cache
            .entry(plan.to_owned())
            .or_insert_with(Vec::new)
            .push(row.clone());
    }
    let mut checked_cache = HashMap::new();
    for row in &mut rows {
        let id = task_id(row)?.to_owned();
        let running = occupied.contains(&id);
        if !row["active_claim_id"].is_null() || !row["holder"].is_null() || running {
            reserved.insert(id.clone(), selected[&id].clone());
        }
        if reserved.contains_key(&id) {
            push_blocker(row, if running { "occupied" } else { "claimed" })?;
        }
        if refused.contains(&id) {
            push_blocker(row, "refused")?;
        }
        if eligible(row) {
            match prerequisites(anvil, &base, row, &mut plan_cache, &mut checked_cache) {
                Ok(commits) => row["prerequisite_commits"] = commits,
                Err(_) => push_blocker(row, "inspect prerequisites in Anvil")?,
            }
        }
    }
    // A selected claim and its recovered local reservation consume one slot.
    // Outside claims only reserve overlapping files and groups.
    let held = reserved
        .keys()
        .filter(|id| selected.contains_key(*id))
        .count();
    let slots = limit.saturating_sub(held);
    let mut offers = Vec::new();
    let mut queues: Vec<_> = plans[cursor..]
        .iter()
        .chain(&plans[..cursor])
        .map(|name| {
            rows.iter()
                .filter(move |row| row["prd_id"] == *name && eligible(row))
        })
        .collect();
    while offers.len() < slots {
        let before = offers.len();
        for queue in &mut queues {
            for row in queue.by_ref() {
                let id = task_id(row)?;
                let scope = &selected[id];
                if reserved.values().any(|other| scope.conflicts(other)) {
                    continue;
                }
                let mut offer = row.clone();
                offer["base"] = json!(base);
                offer["next_step"] = json!("offer");
                offers.push(offer);
                reserved.insert(id.to_owned(), scope.clone());
                break;
            }
            if offers.len() == slots {
                break;
            }
        }
        if before == offers.len() {
            break;
        }
    }
    for row in &mut rows {
        let id = task_id(row)?.to_owned();
        if eligible(row) {
            for (key, other) in &reserved {
                if key != &id && selected[&id].conflicts(other) {
                    push_blocker(row, &format!("conflict:{key}"))?;
                }
            }
        }
        row["next_step"] = json!(if !eligible(row) {
            "inspect"
        } else if reserved.contains_key(&id) {
            "offer"
        } else {
            "wait"
        });
    }
    Ok(json!({"base": base, "offers": offers, "tasks": rows}))
}

fn task_id(row: &Value) -> Result<&str> {
    row["task_id"].as_str().context("Invalid task ID")
}

fn eligible(row: &Value) -> bool {
    row["status"] == "ready" && row["blockers"].as_array().is_some_and(Vec::is_empty)
}

fn push_blocker(row: &mut Value, blocker: &str) -> Result<()> {
    row["blockers"]
        .as_array_mut()
        .context("Invalid task blockers")?
        .push(json!(blocker));
    Ok(())
}

fn plan_rows<'a>(
    anvil: &Anvil,
    cache: &'a mut HashMap<String, Vec<Value>>,
    name: &str,
) -> Result<&'a [Value]> {
    if !cache.contains_key(name) {
        cache.insert(name.to_owned(), anvil.preview(&[name.to_owned()])?);
    }
    Ok(&cache[name])
}

fn prerequisites(
    anvil: &Anvil,
    base: &str,
    row: &mut Value,
    plan_cache: &mut HashMap<String, Vec<Value>>,
    checked_cache: &mut HashMap<String, Option<String>>,
) -> Result<Value> {
    let mut pending = vec![row.clone()];
    let mut visited = HashSet::new();
    let mut commits = json!({});
    while let Some(current) = pending.pop() {
        let mut upstream = BTreeSet::new();
        for dependency in strings(&current["depends_on"])? {
            upstream.insert(dependency.to_owned());
        }
        for name in strings(&current["prerequisites"])? {
            for dependency in plan_rows(anvil, plan_cache, name)? {
                upstream.insert(task_id(dependency)?.to_owned());
            }
        }
        for task in upstream {
            if !visited.insert(task.clone()) {
                continue;
            }
            if !checked_cache.contains_key(&task) {
                let record = anvil.show(&task)?;
                let commit = record["checked_commit"]
                    .as_str()
                    .filter(|tip| record["status"] == "done" && contains(&anvil.repo, base, tip));
                checked_cache.insert(task.clone(), commit.map(str::to_owned));
            }
            let Some(commit) = checked_cache[&task]
                .as_ref()
                .filter(|_| task != row["task_id"])
            else {
                push_blocker(row, &format!("missing-base:{task}"))?;
                continue;
            };
            commits[&task] = json!(commit);
            let dependencies = plan_rows(anvil, plan_cache, task_plan(&task)?)?;
            let dependency = dependencies
                .iter()
                .find(|item| item["task_id"] == task)
                .context("Prerequisite task is missing from its plan")?;
            pending.push(dependency.clone());
        }
    }
    Ok(commits)
}

fn strings(value: &Value) -> Result<Vec<&str>> {
    value
        .as_array()
        .context("Expected an Anvil list")?
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|s| !s.is_empty())
                .context("Expected an Anvil string")
        })
        .collect()
}

#[derive(Clone)]
struct Scope {
    groups: HashSet<String>,
    files: Vec<PathBuf>,
}

impl Scope {
    fn parse(row: &Value) -> Result<Self> {
        Ok(Self {
            groups: strings(&row["conflict_groups"])?
                .into_iter()
                .map(str::to_owned)
                .collect(),
            files: strings(&row["conflict_files"])?
                .into_iter()
                .map(|file| PathBuf::from(casefold(file)))
                .collect(),
        })
    }

    fn conflicts(&self, other: &Self) -> bool {
        !self.groups.is_disjoint(&other.groups)
            || self.files.iter().any(|first| {
                other
                    .files
                    .iter()
                    .any(|second| first.starts_with(second) || second.starts_with(first))
            })
    }
}

fn casefold(value: &str) -> String {
    let mut folded = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            'ß' | 'ẞ' => folded.push_str("ss"),
            'ς' => folded.push('σ'),
            'ſ' => folded.push('s'),
            _ => folded.extend(ch.to_lowercase()),
        }
    }
    folded
}
