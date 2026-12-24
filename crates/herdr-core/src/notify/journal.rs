//! The notification records, read state and mute policy: the App's
//! `TerminalNotificationJournal` and `TerminalNotificationPolicy`, kept by
//! the core. At most 1000 records; a closed one goes after 30 days, an open
//! one (pending, unknown) stays. A removed record is remembered by the
//! revision that removed it, the latest 1000 of them; a cursor older than
//! that (`floor`) reads everything again (`reset`). A new record may alert
//! only once its state held for a second (`alert_ready`), unless it was read,
//! muted or replaced meanwhile. Saving is the caller's (`Saved` is the file).

use super::facts::Activity;
use super::reducer::{Kind, Transition, Update};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const CAPACITY: usize = 1000;
pub const RETENTION_MS: u64 = 30 * 86_400_000;
pub const MAX_SCOPES: usize = 4096;
/// Revisions stay exact as JSON numbers (2^53 - 1) with room to spare.
const MAX_REVISION: u64 = 9_007_199_254_730_000;
const DELIVERY_DELAY_MS: u64 = 1000;

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RecordKind {
    NeedsInput,
    TurnEnded,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Pending,
    Resolved,
    Ended,
    Completed,
    Unknown,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Record {
    pub id: String,
    pub activity: Activity,
    pub kind: RecordKind,
    pub state: State,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub revision: u64,
    pub can_alert: bool,
    /// The policy token and epoch it was recorded under: a later unmute
    /// (a new token) cannot revive it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_epoch: Option<String>,
    #[serde(default)]
    pub alert_ready: bool,
    /// When it became ready to alert, ms since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_ready_ms: Option<u64>,
    /// Read explicitly (`notify.apply`).
    #[serde(default)]
    pub read: bool,
    /// It became ready to alert once (in this run of the core, or ready in
    /// the file it was read from): a request taken up again alerts only if
    /// it never did.
    #[serde(skip)]
    alerted: bool,
}

impl Record {
    fn new(id: String, activity: Activity, kind: RecordKind, state: State, now: u64, can_alert: bool) -> Record {
        Record {
            id,
            activity,
            kind,
            state,
            created_ms: now,
            updated_ms: now,
            revision: 1,
            can_alert,
            delivery_token: None,
            policy_epoch: None,
            alert_ready: false,
            alert_ready_ms: None,
            read: false,
            alerted: false,
        }
    }

    /// Read, or nothing to read: it cannot alert, or its request is over.
    pub fn is_read(&self) -> bool {
        self.read || !self.can_alert || matches!(self.state, State::Resolved | State::Ended)
    }

    fn open(&self) -> bool {
        matches!(self.state, State::Pending | State::Unknown)
    }

    fn valid(&self) -> bool {
        const EXACT: u64 = 9_007_199_254_740_991;
        super::valid_uuid(&self.id)
            && super::valid_activity(&self.activity)
            && self.created_ms >= 1
            && self.updated_ms >= self.created_ms
            && self.updated_ms <= EXACT
            && (1..=EXACT).contains(&self.revision)
            && ((self.kind == RecordKind::NeedsInput) == (self.state != State::Completed))
            && self.delivery_token.is_some() == self.policy_epoch.is_some()
            && self.delivery_token.as_deref().is_none_or(super::valid_uuid)
            && self.policy_epoch.as_deref().is_none_or(super::valid_uuid)
            && (!self.alert_ready || self.delivery_token.is_some())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub muted: bool,
    pub delivery_token: String,
}

/// Mutes by scope (a terminal's target). A missing scope is enabled. Each
/// change gives the scope a new token, so events captured before a mute
/// never come back after the unmute.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub epoch: String,
    pub revision: u64,
    pub scopes: BTreeMap<String, Scope>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ScopeLimit;

impl Default for Policy {
    fn default() -> Policy {
        Policy::new()
    }
}

impl Policy {
    pub fn new() -> Policy {
        Policy { epoch: super::new_uuid(), revision: 1, scopes: BTreeMap::new() }
    }

    fn valid(&self) -> bool {
        let tokens: HashSet<&str> = self.scopes.values().map(|s| s.delivery_token.as_str()).collect();
        super::valid_uuid(&self.epoch)
            && (1..9_007_199_254_740_991).contains(&self.revision)
            && self.scopes.len() <= MAX_SCOPES
            && self.scopes.keys().all(|k| super::unbase64(k).is_some_and(|b| b.len() == 32))
            && tokens.len() == self.scopes.len()
            && self.scopes.values().all(|s| super::valid_uuid(&s.delivery_token) && s.delivery_token != self.epoch)
    }

    pub fn is_muted(&self, scope: &str) -> bool {
        self.scopes.get(scope).is_some_and(|s| s.muted)
    }

    fn token(&self, scope: &str) -> &str {
        self.scopes.get(scope).map_or(&self.epoch, |s| &s.delivery_token)
    }

    fn allows(&self, record: &Record) -> bool {
        let scope = &record.activity.target;
        record.policy_epoch.as_deref() == Some(self.epoch.as_str())
            && record.delivery_token.as_deref() == Some(self.token(scope))
            && !self.is_muted(scope)
    }

    fn set_muted(&mut self, scope: &str, muted: bool) -> Result<(), ScopeLimit> {
        if self.is_muted(scope) == muted {
            return Ok(());
        }
        if !self.scopes.contains_key(scope) && self.scopes.len() >= MAX_SCOPES {
            return Err(ScopeLimit);
        }
        self.scopes.insert(scope.into(), Scope { muted, delivery_token: super::new_uuid() });
        self.revision += 1;
        Ok(())
    }
}

/// `notifications.json`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Saved {
    pub epoch: String,
    pub revision: u64,
    /// Removals at or below this revision are forgotten.
    pub floor: u64,
    pub records: Vec<Record>,
    /// Removed record ids by the revision that removed them.
    pub removed: BTreeMap<String, u64>,
    /// Discardable on its own: a bad policy never costs records or reads.
    #[serde(default, deserialize_with = "lenient_policy")]
    pub policy: Option<Policy>,
    /// Written by a core that stopped cleanly: everything it exposed is in
    /// here. Otherwise clients may hold revisions this file never saw, so the
    /// next start begins a new epoch.
    #[serde(default)]
    pub clean: bool,
}

fn lenient_policy<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Policy>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value::<Policy>(value).ok().filter(Policy::valid))
}

impl Saved {
    fn fresh() -> Saved {
        Saved {
            epoch: super::new_uuid(),
            revision: 0,
            floor: 0,
            records: Vec::new(),
            removed: BTreeMap::new(),
            policy: None,
            clean: false,
        }
    }

    fn valid(&self) -> bool {
        let ids: HashSet<&str> = self.records.iter().map(|r| r.id.as_str()).collect();
        super::valid_uuid(&self.epoch)
            && self.records.len() <= CAPACITY
            && self.removed.len() <= CAPACITY
            && ids.len() == self.records.len()
            && self.floor <= self.revision
            && self.revision < MAX_REVISION
            && self.removed.keys().all(|id| super::valid_uuid(id) && !ids.contains(id.as_str()))
            && self.removed.values().all(|r| *r > 0 && *r <= self.revision)
            && self.records.iter().all(|r| r.valid() && r.revision <= self.revision)
    }
}

/// How a load went, for the log.
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    New,
    Clean,
    /// Not stopped cleanly: kept, under a new epoch.
    Unclean,
    Invalid,
}

pub struct Journal {
    pub saved: Saved,
    pub policy: Policy,
    aliases: HashMap<String, String>,
    observed: HashMap<String, Activity>,
    /// Records waiting out their second, by id: the state they must still be in.
    deliveries: HashMap<String, (Activity, u64)>,
    /// What the last pass looked at: the activities as far as records go
    /// (target, agent, process, status) and the requests still waiting.
    last: Option<(Vec<[String; 4]>, Vec<Transition>)>,
    /// Passes that looked at the records (an update that changes nothing
    /// they depend on takes none).
    pub passes: u64,
    /// The final write took them: nothing changes any more.
    frozen: bool,
}

/// One mute change from a client.
pub struct MuteChange {
    pub scope: String,
    pub muted: bool,
}

fn same_delivery_state(a: &Activity, b: &Activity) -> bool {
    a.target == b.target && a.agent == b.agent && a.instance == b.instance && a.status == b.status
}

impl Journal {
    /// From the file's bytes (None: no file). A pending request saved before is
    /// no proof that it still waits: it becomes unknown.
    pub fn load(bytes: Option<&[u8]>) -> (Journal, Loaded) {
        let parsed = bytes.map(|b| serde_json::from_slice::<Saved>(b).ok().filter(Saved::valid));
        let (mut saved, loaded) = match parsed {
            None => (Saved::fresh(), Loaded::New),
            Some(None) => (Saved::fresh(), Loaded::Invalid),
            Some(Some(saved)) if saved.clean => (saved, Loaded::Clean),
            Some(Some(mut saved)) => {
                saved.epoch = super::new_uuid();
                (saved, Loaded::Unclean)
            }
        };
        saved.clean = false;
        let policy = saved.policy.take().unwrap_or_else(Policy::new);
        for i in 0..saved.records.len() {
            // Ready when it was written: it alerted before this start.
            saved.records[i].alerted = saved.records[i].alert_ready;
            if saved.records[i].state == State::Pending {
                saved.revision += 1;
                saved.records[i].state = State::Unknown;
                saved.records[i].revision = saved.revision;
            }
        }
        let journal = Journal {
            saved,
            policy,
            aliases: HashMap::new(),
            observed: HashMap::new(),
            deliveries: HashMap::new(),
            last: None,
            passes: 0,
            frozen: false,
        };
        (journal, loaded)
    }

    /// What to write: the records and the policy.
    pub fn file(&self, clean: bool) -> Saved {
        Saved { policy: Some(self.policy.clone()), clean, ..self.saved.clone() }
    }

    /// Nothing more may change: the revisions ran out, or the final write took them.
    pub fn full(&self) -> bool {
        self.frozen || self.saved.revision >= MAX_REVISION
    }

    /// The final write at a clean stop: from here on nothing changes, so no
    /// client sees a revision the file doesn't hold.
    pub fn freeze(&mut self) {
        self.frozen = true;
    }

    pub fn frozen(&self) -> bool {
        self.frozen
    }

    /// Closed records past their 30 days go (also when nothing else happens).
    pub fn expire(&mut self, now: u64) {
        if !self.full() {
            self.retain(now);
        }
    }

    fn observe(&mut self, update: &Update) {
        self.observed = update.activities.iter().map(|a| (a.target.clone(), a.clone())).collect();
        let observed = &self.observed;
        self.deliveries.retain(|_, (activity, _)| {
            observed.get(&activity.target).is_some_and(|now| same_delivery_state(now, activity))
        });
    }

    /// Records what an update observed; returns the records it changed and
    /// how many of those are new.
    pub fn apply(&mut self, update: &Update, now: u64, mono: u64) -> (Vec<Record>, usize) {
        if self.full() {
            return (Vec::new(), 0);
        }
        // A title (or anything else records don't hold) changed and nothing
        // else: what follows would change nothing, so it is not done.
        let key: Vec<[String; 4]> = update
            .activities
            .iter()
            .map(|a| [a.target.clone(), a.agent.clone(), a.instance.clone(), a.status.clone()])
            .collect();
        let unchanged = update.transitions.is_empty()
            && self.last.as_ref().is_some_and(|(k, pending)| *k == key && *pending == update.pending);
        self.observe(update);
        if unchanged {
            return (Vec::new(), 0);
        }
        self.last = Some((key, update.pending.clone()));
        self.passes += 1;
        let start = self.saved.revision;
        let mut tx = Tx {
            index: self.saved.records.iter().enumerate().map(|(i, r)| (r.id.clone(), i)).collect(),
            saved: &mut self.saved,
            policy: &self.policy,
            now,
            inserted: HashSet::new(),
            resumed: HashSet::new(),
        };
        let mut aliases = self.aliases.clone();
        let activities: HashMap<&str, &Activity> = update.activities.iter().map(|a| (a.target.as_str(), a)).collect();
        for t in &update.transitions {
            if t.kind == Kind::TurnEnded {
                let record =
                    Record::new(t.id.clone(), t.activity.clone(), RecordKind::TurnEnded, State::Completed, now, true);
                tx.put(record);
            } else if let Some(mut record) = tx.request(t, t.kind == Kind::NeedsInput, &mut aliases) {
                record.activity = t.activity.clone();
                match t.kind {
                    Kind::NeedsInput => {
                        record.state = State::Pending;
                        record.can_alert = true;
                    }
                    Kind::InputResolved => record.state = State::Resolved,
                    Kind::SessionEnded => record.state = State::Ended,
                    Kind::TurnEnded => {}
                }
                tx.put(record);
            }
        }
        for p in &update.pending {
            if let Some(mut record) = tx.request(p, false, &mut aliases) {
                record.activity = p.activity.clone();
                record.state = if matches!(p.activity.status.as_str(), "blocked" | "error") {
                    State::Pending
                } else {
                    State::Unknown
                };
                tx.put(record);
            }
        }
        // The core is the source and always answers: an agent that is gone,
        // or replaced, ends what it asked and cannot alert a finished turn.
        let ids: Vec<usize> = (0..tx.saved.records.len()).collect();
        for &i in &ids {
            let record = &tx.saved.records[i];
            if !matches!(record.state, State::Pending | State::Unknown | State::Completed) {
                continue;
            }
            let current = activities.get(record.activity.target.as_str());
            if current.is_none_or(|c| c.agent != record.activity.agent || c.instance != record.activity.instance) {
                let mut record = record.clone();
                if record.kind == RecordKind::NeedsInput {
                    record.state = State::Ended;
                } else {
                    record.can_alert = false;
                }
                tx.put(record);
            }
        }
        // A ready alert must not outlive its state: unread history stays, readiness goes.
        for &i in &ids {
            let record = &tx.saved.records[i];
            if record.alert_ready
                && !self.observed.get(&record.activity.target).is_some_and(|o| same_delivery_state(o, &record.activity))
            {
                let mut record = record.clone();
                record.alert_ready = false;
                record.alert_ready_ms = None;
                tx.put(record);
            }
        }
        // A request answered while nobody watched: resolved by the same process,
        // never by another one.
        for &i in &ids {
            let record = &tx.saved.records[i];
            if record.kind != RecordKind::NeedsInput || !record.open() {
                continue;
            }
            let Some(current) = activities.get(record.activity.target.as_str()) else { continue };
            let mut record = record.clone();
            if current.instance != record.activity.instance {
                record.state = State::Unknown;
            } else if matches!(current.status.as_str(), "working" | "idle" | "done") {
                record.state = State::Resolved;
                record.activity = (*current).clone();
            } else if current.status == "unknown" {
                record.state = State::Ended;
            }
            tx.put(record);
        }
        let (inserted, resumed) = (std::mem::take(&mut tx.inserted), std::mem::take(&mut tx.resumed));
        self.retain(now);
        let kept: HashSet<&str> = self.saved.records.iter().map(|r| r.id.as_str()).collect();
        self.aliases = aliases.into_iter().filter(|(_, id)| kept.contains(id.as_str())).collect();
        if self.saved.revision == start {
            return (Vec::new(), 0);
        }
        let changed: Vec<Record> = self.saved.records.iter().filter(|r| r.revision > start).cloned().collect();
        let new = changed.iter().filter(|r| inserted.contains(&r.id)).count();
        self.enqueue(&changed, &(&inserted | &resumed), mono);
        (changed, new)
    }

    /// Open records stay; closed ones for 30 days; the newest 1000 in all.
    fn retain(&mut self, now: u64) {
        let saved = &mut self.saved;
        let precedes = |a: &Record, b: &Record| -> std::cmp::Ordering {
            b.open().cmp(&a.open()).then(b.updated_ms.cmp(&a.updated_ms)).then(a.id.cmp(&b.id))
        };
        let expired = |r: &Record| !r.open() && now.saturating_sub(r.updated_ms) > RETENTION_MS;
        if saved.records.len() <= CAPACITY
            && !saved.records.iter().any(expired)
            && saved.records.is_sorted_by(|a, b| precedes(a, b).is_le())
        {
            return;
        }
        let mut kept: Vec<Record> = saved
            .records
            .iter()
            .filter(|r| r.open() || now.saturating_sub(r.updated_ms) <= RETENTION_MS)
            .cloned()
            .collect();
        if !kept.is_sorted_by(|a, b| precedes(a, b).is_le()) {
            kept.sort_by(precedes);
        }
        kept.truncate(CAPACITY);
        let ids: HashSet<&str> = kept.iter().map(|r| r.id.as_str()).collect();
        for record in &saved.records {
            if !ids.contains(record.id.as_str()) {
                saved.revision += 1;
                saved.removed.insert(record.id.clone(), saved.revision);
            }
        }
        if saved.removed.len() > CAPACITY {
            let mut removed: Vec<(String, u64)> = std::mem::take(&mut saved.removed).into_iter().collect();
            removed.sort_by_key(|r| std::cmp::Reverse(r.1));
            saved.floor = saved.floor.max(removed[CAPACITY].1);
            removed.truncate(CAPACITY);
            saved.removed = removed.into_iter().collect();
        }
        if kept.len() != saved.records.len() || kept != saved.records {
            saved.records = kept;
        }
    }

    /// Only a newly recorded event starts its second (`new`: those, and the
    /// requests taken up again that never alerted); one per scope.
    fn enqueue(&mut self, changed: &[Record], new: &HashSet<String>, mono: u64) {
        for record in changed {
            let eligible = record.can_alert
                && !record.is_read()
                && !record.alert_ready
                && matches!(record.state, State::Pending | State::Completed)
                && self.policy.allows(record);
            if !eligible || !new.contains(&record.id) || self.deliveries.contains_key(&record.id) {
                continue;
            }
            let Some(current) = self.observed.get(&record.activity.target) else { continue };
            if !same_delivery_state(current, &record.activity) {
                continue;
            }
            let scope = &record.activity.target;
            self.deliveries.retain(|_, (a, _)| &a.target != scope);
            self.deliveries.insert(record.id.clone(), (current.clone(), mono + DELIVERY_DELAY_MS));
        }
    }

    /// When the next record's second is up (monotonic ms).
    pub fn next_delivery(&self) -> Option<u64> {
        self.deliveries.values().map(|(_, due)| *due).min()
    }

    /// Records whose state held for their second become ready to alert.
    pub fn deliver_due(&mut self, now: u64, mono: u64) -> usize {
        let due: Vec<(String, Activity)> = self
            .deliveries
            .iter()
            .filter(|(_, (_, at))| *at <= mono)
            .map(|(id, (a, _))| (id.clone(), a.clone()))
            .collect();
        let mut ready = 0;
        for (id, activity) in &due {
            self.deliveries.remove(id);
            if self.full() {
                continue;
            }
            let held = self.observed.get(&activity.target).is_some_and(|o| same_delivery_state(o, activity));
            let policy = &self.policy;
            let Some(record) = self.saved.records.iter_mut().find(|r| &r.id == id) else { continue };
            if !held
                || record.is_read()
                || !record.can_alert
                || record.alert_ready
                || !matches!(record.state, State::Pending | State::Completed)
                || !policy.allows(record)
            {
                continue;
            }
            self.saved.revision += 1;
            record.revision = self.saved.revision;
            record.alert_ready = true;
            record.alert_ready_ms = Some(now);
            record.alerted = true;
            ready += 1;
        }
        ready
    }

    /// Marks records read by id; ids it doesn't have are ignored. Returns how many changed.
    pub fn mark_read(&mut self, ids: &HashSet<String>) -> usize {
        let mut changed = 0;
        for record in &mut self.saved.records {
            if ids.contains(&record.id) && !record.is_read() && !self.frozen && self.saved.revision < MAX_REVISION {
                record.read = true;
                self.saved.revision += 1;
                record.revision = self.saved.revision;
                changed += 1;
            }
        }
        changed
    }

    /// Mute changes, all or none, if the policy is still the one the caller
    /// saw. Ok(false): it changed meanwhile (read it again and retry).
    pub fn apply_policy(&mut self, changes: &[MuteChange], expect: Option<(&str, u64)>) -> Result<bool, ScopeLimit> {
        if changes.is_empty() {
            return Ok(true);
        }
        if expect != Some((self.policy.epoch.as_str(), self.policy.revision)) || self.full() {
            return Ok(false);
        }
        let mut policy = self.policy.clone();
        for change in changes {
            policy.set_muted(&change.scope, change.muted)?;
        }
        if policy == self.policy {
            return Ok(true);
        }
        self.saved.revision += 1;
        self.policy = policy;
        let (policy, records) = (&self.policy, &self.saved.records);
        self.deliveries.retain(|id, _| records.iter().find(|r| &r.id == id).is_some_and(|r| policy.allows(r)));
        Ok(true)
    }

    /// Terminals that are gone take their mutes with them, and their records
    /// can no longer alert. `live`: every terminal's target here.
    pub fn retire(&mut self, live: &HashSet<String>) -> usize {
        let gone: Vec<String> = self.policy.scopes.keys().filter(|s| !live.contains(*s)).cloned().collect();
        let retired: Vec<usize> = (0..self.saved.records.len())
            .filter(|i| {
                let r = &self.saved.records[*i];
                !live.contains(&r.activity.target) && r.delivery_token.is_some()
            })
            .collect();
        if (gone.is_empty() && retired.is_empty()) || self.full() {
            return 0;
        }
        for scope in &gone {
            self.policy.scopes.remove(scope);
        }
        if !gone.is_empty() {
            self.policy.revision += 1;
        }
        for &i in &retired {
            self.saved.revision += 1;
            let r = &mut self.saved.records[i];
            r.revision = self.saved.revision;
            r.delivery_token = None;
            r.policy_epoch = None;
            r.alert_ready = false;
            r.alert_ready_ms = None;
        }
        self.saved.revision += 1;
        self.deliveries.retain(|_, (a, _)| live.contains(&a.target));
        gone.len() + retired.len()
    }
}

/// One update's changes to the records.
struct Tx<'a> {
    saved: &'a mut Saved,
    index: HashMap<String, usize>,
    policy: &'a Policy,
    now: u64,
    inserted: HashSet<String>,
    /// Requests over, now waiting again, that never became ready to alert.
    resumed: HashSet<String>,
}

impl Tx<'_> {
    /// Replaces a record when anything but its revision and time changed,
    /// keeping its read mark; a new one takes the policy it is recorded under.
    fn put(&mut self, mut value: Record) {
        match self.index.get(&value.id) {
            Some(&i) => {
                let existing = &self.saved.records[i];
                value.read = existing.read;
                value.alerted = existing.alerted;
                if !existing.open() && value.state == State::Pending && !existing.alerted {
                    self.resumed.insert(value.id.clone());
                }
                let mut comparison = value.clone();
                comparison.revision = existing.revision;
                comparison.updated_ms = existing.updated_ms;
                if comparison == *existing {
                    return;
                }
                self.saved.revision += 1;
                value.revision = self.saved.revision;
                value.updated_ms = self.now.max(value.created_ms).max(existing.updated_ms);
                self.saved.records[i] = value;
            }
            None => {
                value.delivery_token = Some(self.policy.token(&value.activity.target).into());
                value.policy_epoch = Some(self.policy.epoch.clone());
                value.alert_ready = false;
                value.alert_ready_ms = None;
                self.saved.revision += 1;
                value.revision = self.saved.revision;
                self.index.insert(value.id.clone(), self.saved.records.len());
                self.inserted.insert(value.id.clone());
                self.saved.records.push(value);
            }
        }
    }

    /// The record a request transition is about: by its id (or the record
    /// it was joined to), else the open request of the same process; a new
    /// one only for a new request.
    fn request(&self, t: &Transition, alert: bool, aliases: &mut HashMap<String, String>) -> Option<Record> {
        let by_id = aliases.get(&t.id).unwrap_or(&t.id);
        let existing = self.index.get(by_id).map(|&i| self.saved.records[i].clone()).or_else(|| {
            self.saved
                .records
                .iter()
                .find(|r| {
                    r.kind == RecordKind::NeedsInput
                        && r.open()
                        && r.activity.target == t.activity.target
                        && r.activity.agent == t.activity.agent
                        && r.activity.instance == t.activity.instance
                })
                .cloned()
        });
        if existing.is_none() && t.kind != Kind::NeedsInput {
            return None;
        }
        let id = existing.as_ref().map_or_else(|| t.id.clone(), |r| r.id.clone());
        aliases.retain(|k, v| *v != id || *k == t.id);
        aliases.insert(t.id.clone(), id.clone());
        Some(existing.unwrap_or_else(|| {
            Record::new(id, t.activity.clone(), RecordKind::NeedsInput, State::Pending, self.now, alert)
        }))
    }
}
