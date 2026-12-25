//! Nearshell's agent notifications (`crate::notify`): read them by revision,
//! mark them read and mute terminals, hear when they change.
use super::*;
use crate::notify::journal::{MuteChange, Record};
use crate::notify::{Mark, facts::Activity, unbase64, valid_uuid};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Records a page holds at most.
const PAGE: usize = 64;
const MAX_READS: usize = 256;
const MAX_MUTES: usize = 64;

/// Where a reader is in the records, or which policy it has.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq, Eq)]
pub struct NotifyCursor {
    pub epoch: String,
    pub revision: u64,
}

#[derive(Deserialize, JsonSchema)]
pub struct NotifyReadParams {
    /// The cursor of the last page read; none reads everything.
    #[serde(default)]
    pub after: Option<NotifyCursor>,
    /// Records in this page, at most 64 (the default).
    #[serde(default)]
    pub limit: Option<usize>,
    /// The policy the reader has: the last page carries the policy unless it is this one.
    #[serde(default)]
    pub policy: Option<NotifyCursor>,
}

/// One mute: a scope (a terminal's `target`) muted or not.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct NotifyScope {
    pub scope: String,
    pub muted: bool,
    /// Its token: records captured under another one never alert.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub delivery_token: String,
}

#[derive(Serialize, JsonSchema, Clone, Debug)]
pub struct NotifyPolicy {
    pub epoch: String,
    pub revision: u64,
    pub scopes: Vec<NotifyScope>,
}

#[derive(Serialize, JsonSchema)]
pub struct NotifyReadResult {
    /// The cursor after this page: the next page (or the next read) starts here.
    pub epoch: String,
    pub revision: u64,
    /// Forget what you have: this page starts everything over (a new epoch,
    /// or a cursor from before what removals are remembered).
    pub reset: bool,
    /// Another page follows: read again with this cursor now.
    pub more: bool,
    /// Records changed after the given cursor, up to this one, by revision.
    /// `read` here also counts a record with nothing left to read.
    pub records: Vec<Record>,
    /// Ids of records removed after the given cursor.
    pub removed: Vec<String>,
    /// The last page: every agent's activity now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activities: Option<Vec<Activity>>,
    /// The last page, when the reader's policy is another: the policy now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<NotifyPolicy>,
}

#[derive(Deserialize, JsonSchema)]
pub struct NotifyApplyParams {
    /// Event ids to mark read (at most 256); unknown ones are ignored.
    #[serde(default)]
    pub reads: Vec<String>,
    /// Mutes to change (at most 64): all or none.
    #[serde(default)]
    pub mute: Vec<NotifyScope>,
    /// The policy the mutes were chosen against (required with `mute`): they
    /// apply only if it is still the current one.
    #[serde(default)]
    pub expect_policy: Option<NotifyCursor>,
}

#[derive(Serialize, JsonSchema)]
pub struct NotifyApplyResult {
    pub reads_accepted: bool,
    pub policy_accepted: bool,
    /// Why the mutes were not applied: `conflict` (the policy changed: read it
    /// and retry), `scope_limit` (4096 scopes), or empty.
    pub rejection: String,
    /// The policy now.
    pub policy: NotifyPolicy,
}

#[derive(Serialize, JsonSchema)]
pub struct NotifySubscribed {
    /// Where `notify` notifications arrive: `{epoch, revision, activity, list}`,
    /// the latest only. Read when they differ from what you have: `list`
    /// counts the changes of what `layout.get` gives with `terminals`.
    pub channel: u32,
    pub epoch: String,
    pub revision: u64,
    pub activity: u64,
    pub list: u64,
}

fn policy_now(p: &crate::notify::journal::Policy) -> NotifyPolicy {
    NotifyPolicy {
        epoch: p.epoch.clone(),
        revision: p.revision,
        scopes: p
            .scopes
            .iter()
            .map(|(scope, s)| NotifyScope {
                scope: scope.clone(),
                muted: s.muted,
                delivery_token: s.delivery_token.clone(),
            })
            .collect(),
    }
}

pub(super) async fn notify_read(call: Ctx<'_>, p: NotifyReadParams) -> Result<NotifyReadResult, RpcError> {
    let limit = p.limit.unwrap_or(PAGE);
    if !(1..=PAGE).contains(&limit) {
        return Err(RpcError::invalid_params("limit is 1 to 64"));
    }
    let activities = call.notify.activities();
    let j = call.notify.journal.lock().unwrap_or_else(|e| e.into_inner());
    let saved = &j.saved;
    let reset = p
        .after
        .as_ref()
        .is_none_or(|a| a.epoch != saved.epoch || a.revision < saved.floor || a.revision > saved.revision);
    let from = if reset { 0 } else { p.after.as_ref().map_or(0, |a| a.revision) };
    let mut records: Vec<&Record> = saved.records.iter().filter(|r| r.revision > from).collect();
    records.sort_by_key(|r| r.revision);
    let more = records.len() > limit;
    records.truncate(limit);
    let revision = if more { records.last().map_or(saved.revision, |r| r.revision) } else { saved.revision };
    let mut removed: Vec<(&String, &u64)> =
        if reset { Vec::new() } else { saved.removed.iter().filter(|(_, r)| **r > from && **r <= revision).collect() };
    removed.sort_by_key(|(_, r)| **r);
    let known = NotifyCursor { epoch: j.policy.epoch.clone(), revision: j.policy.revision };
    Ok(NotifyReadResult {
        epoch: saved.epoch.clone(),
        revision,
        reset,
        more,
        records: records
            .into_iter()
            .map(|r| {
                let mut r = r.clone();
                r.read = r.is_read();
                r
            })
            .collect(),
        removed: removed.into_iter().map(|(id, _)| id.clone()).collect(),
        activities: (!more).then_some(activities),
        policy: (!more && p.policy.as_ref() != Some(&known)).then(|| policy_now(&j.policy)),
    })
}

pub(super) async fn notify_apply(call: Ctx<'_>, p: NotifyApplyParams) -> Result<NotifyApplyResult, RpcError> {
    if p.reads.len() > MAX_READS || p.mute.len() > MAX_MUTES {
        return Err(RpcError::invalid_params("at most 256 reads and 64 mutes a call"));
    }
    if !p.reads.iter().all(|id| valid_uuid(id)) {
        return Err(RpcError::invalid_params("reads are event ids: lower-case UUIDs"));
    }
    let scopes: HashSet<&str> = p.mute.iter().map(|m| m.scope.as_str()).collect();
    if scopes.len() != p.mute.len() || !p.mute.iter().all(|m| unbase64(&m.scope).is_some_and(|s| s.len() == 32)) {
        return Err(RpcError::invalid_params("each mute names a different scope: base64 of 32 bytes"));
    }
    let changes: Vec<MuteChange> =
        p.mute.iter().map(|m| MuteChange { scope: m.scope.clone(), muted: m.muted }).collect();
    let reads: HashSet<String> = p.reads.into_iter().collect();
    let (accepted, rejection, policy, revision, changed) = {
        let mut j = call.notify.journal.lock().unwrap_or_else(|e| e.into_inner());
        if j.frozen() {
            return Err(RpcError::new("unavailable", "the core is stopping", "apply again once it is back"));
        }
        let before = j.saved.revision;
        let read = j.mark_read(&reads);
        let expect = p.expect_policy.as_ref().map(|c| (c.epoch.as_str(), c.revision));
        let (accepted, rejection) = match j.apply_policy(&changes, expect) {
            Ok(true) => (true, ""),
            Ok(false) => (false, "conflict"),
            Err(_) => (false, "scope_limit"),
        };
        if !changes.is_empty() {
            let result = if accepted { "applied" } else { rejection };
            crate::notify::log(
                "policy",
                &[("result", crate::notify::F::C(result)), ("count", crate::notify::F::N(changes.len() as u64))],
            );
        }
        if read > 0 {
            crate::notify::log("read", &[("records", crate::notify::F::N(read as u64))]);
        }
        (accepted, rejection, policy_now(&j.policy), j.saved.revision, j.saved.revision != before)
    };
    // Acknowledged once it is in the file.
    if changed {
        call.notify.saved(revision).await?;
    }
    Ok(NotifyApplyResult { reads_accepted: true, policy_accepted: accepted, rejection: rejection.into(), policy })
}

pub(super) async fn notify_subscribe(call: Ctx<'_>, _: Empty) -> Result<NotifySubscribed, RpcError> {
    let Some(conn) = call.conn else {
        return Err(RpcError::new(
            "needs_framed",
            "notify.subscribe needs a framed connection",
            "send hello with framed: true first",
        ));
    };
    let channel = conn.new_channel();
    let mark: Mark = {
        let st = call.lock();
        conn.admit(&st)?;
        let mark = call.notify.mark();
        if !call.notify.subscribe(conn, channel, mark.clone()) {
            return Err(RpcError::new(
                "capacity",
                "this connection is subscribed already",
                "keep the channel it has, or open another connection",
            ));
        }
        mark
    };
    let Mark { epoch, revision, activity, list } = mark;
    Ok(NotifySubscribed { channel, epoch, revision, activity, list })
}
