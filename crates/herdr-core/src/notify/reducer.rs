//! Agent activity into notification transitions: the App's
//! `TerminalAgentActivityReducer`, for one source that is always there (the
//! core is the source). A baseline exposes pending requests without alerting
//! for targets never seen; a known target that becomes blocked alerts, even
//! in a baseline. Replacing the agent or its process ends what it had pending.
//! An agent out of sight ends it too, but the same process still blocked when
//! it is seen again takes the same request up again: nothing was seen of it
//! in between, so it is one wait, not a second one to alert for.
//! A turn ends once when an instance seen working or blocked goes idle or
//! done; error and unknown (cleared, or a root naming another agent) never
//! count as a finished turn.

use super::facts::Activity;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// How many requests of agents out of sight are remembered: the oldest go.
const OUT_OF_SIGHT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    NeedsInput,
    InputResolved,
    TurnEnded,
    SessionEnded,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub kind: Kind,
    /// A blocked episode keeps its id until it resolves or ends.
    pub id: String,
    pub activity: Activity,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Update {
    /// Every activity now, by target.
    pub activities: Vec<Activity>,
    pub transitions: Vec<Transition>,
    /// The episodes still waiting for input.
    pub pending: Vec<Transition>,
}

#[derive(Default)]
pub struct Reducer {
    /// What the last update saw, by target: None before the first.
    seen: Option<BTreeMap<String, Activity>>,
    pending: HashMap<String, String>,
    /// Targets whose instance was seen working or blocked since its turn last ended.
    turns: HashSet<String>,
    /// Requests ended because their agent went out of sight, until its
    /// target is seen again: the activity then, and the request's id.
    out_of_sight: VecDeque<(Activity, String)>,
}

fn same_process(a: &Activity, b: &Activity) -> bool {
    a.agent == b.agent && a.instance == b.instance
}

impl Reducer {
    /// `activities`: every terminal's activity now. `baseline`: a fresh start
    /// (the notifier's first look, or a resync after it fell behind).
    pub fn apply(&mut self, activities: Vec<Activity>, baseline: bool, new_id: &mut dyn FnMut() -> String) -> Update {
        let mut transitions = Vec::new();
        let establish = baseline || self.seen.is_none();
        let previous = self.seen.take().unwrap_or_default();
        let next: BTreeMap<String, Activity> = activities.into_iter().map(|a| (a.target.clone(), a)).collect();
        for old in previous.values() {
            if next.get(&old.target).is_none_or(|now| !same_process(now, old)) {
                self.turns.remove(&old.target);
                if let Some(id) = self.pending.remove(&old.target) {
                    if !next.contains_key(&old.target) {
                        self.out_of_sight.push_back((old.clone(), id.clone()));
                        if self.out_of_sight.len() > OUT_OF_SIGHT {
                            self.out_of_sight.pop_front();
                        }
                    }
                    transitions.push(Transition { kind: Kind::SessionEnded, id, activity: old.clone() });
                }
            }
        }
        for activity in next.values() {
            let old = previous.get(&activity.target);
            if old.is_some_and(|old| !same_process(old, activity)) {
                self.turns.remove(&activity.target);
            }
            let status = activity.status.as_str();
            let ended = |kind, id| Transition { kind, id, activity: activity.clone() };
            // Seen again: its request from before it went out of sight, if it is the same wait.
            let before = self.out_of_sight.iter().position(|(was, _)| was.target == activity.target);
            let resumed = before
                .and_then(|at| self.out_of_sight.remove(at))
                .filter(|(was, _)| same_process(was, activity) && matches!(status, "blocked" | "error"))
                .map(|(_, id)| id);
            if matches!(status, "blocked" | "error") {
                if !self.pending.contains_key(&activity.target) {
                    let id = resumed.unwrap_or_else(&mut *new_id);
                    self.pending.insert(activity.target.clone(), id.clone());
                    if !establish || old.is_some() {
                        transitions.push(ended(Kind::NeedsInput, id));
                    }
                }
            } else if status == "unknown" {
                if let Some(id) = self.pending.remove(&activity.target) {
                    transitions.push(ended(Kind::SessionEnded, id));
                }
            } else if matches!(status, "working" | "idle" | "done")
                && let Some(id) = self.pending.remove(&activity.target)
            {
                transitions.push(ended(Kind::InputResolved, id));
            }
            match status {
                "working" | "blocked" => {
                    self.turns.insert(activity.target.clone());
                }
                "idle" | "done" => {
                    if self.turns.remove(&activity.target) {
                        transitions.push(ended(Kind::TurnEnded, new_id()));
                    }
                }
                _ => {
                    self.turns.remove(&activity.target);
                }
            }
        }
        let pending = next
            .values()
            .filter_map(|a| {
                let id = self.pending.get(&a.target)?;
                Some(Transition { kind: Kind::NeedsInput, id: id.clone(), activity: a.clone() })
            })
            .collect();
        let activities = next.values().cloned().collect();
        self.seen = Some(next);
        Update { activities, transitions, pending }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn activity(target: &str, status: &str, instance: &str) -> Activity {
        Activity {
            target: target.into(),
            terminal: "t1".into(),
            agent: "claude".into(),
            title: "claude".into(),
            project: String::new(),
            status: status.into(),
            instance: instance.into(),
        }
    }

    fn kinds(r: &mut Reducer, list: Vec<Activity>, n: &mut u32) -> Vec<Kind> {
        let mut id = || {
            *n += 1;
            n.to_string()
        };
        r.apply(list, false, &mut id).transitions.into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn the_first_look_is_a_baseline_and_a_known_target_alerts() {
        let mut r = Reducer::default();
        let mut n = 0;
        assert_eq!(kinds(&mut r, vec![activity("a", "blocked", "1@1")], &mut n), [], "never seen: no alert");
        assert_eq!(kinds(&mut r, vec![activity("a", "working", "1@1")], &mut n), [Kind::InputResolved]);
        assert_eq!(kinds(&mut r, vec![activity("a", "idle", "1@1")], &mut n), [Kind::TurnEnded]);
        assert_eq!(kinds(&mut r, vec![activity("a", "idle", "1@1")], &mut n), [], "a turn ends once");
        assert_eq!(kinds(&mut r, vec![activity("a", "blocked", "1@1")], &mut n), [Kind::NeedsInput]);
        assert_eq!(
            kinds(&mut r, vec![activity("a", "blocked", "2@1")], &mut n),
            [Kind::SessionEnded, Kind::NeedsInput],
            "a new process ends the old request and asks again"
        );
        assert_eq!(kinds(&mut r, vec![], &mut n), [Kind::SessionEnded]);
    }

    #[test]
    fn a_process_still_blocked_when_seen_again_takes_its_request_up_again() {
        let mut r = Reducer::default();
        let mut n = 0;
        let mut look = |r: &mut Reducer, list: Vec<Activity>| {
            let mut id = || {
                n += 1;
                n.to_string()
            };
            let transitions = r.apply(list, false, &mut id).transitions;
            transitions.into_iter().map(|t| (t.kind, t.id)).collect::<Vec<_>>()
        };
        let (asked, ended) =
            (|id: &str| (Kind::NeedsInput, id.to_string()), |id: &str| (Kind::SessionEnded, id.into()));
        look(&mut r, vec![activity("a", "working", "1@1")]);
        assert_eq!(look(&mut r, vec![activity("a", "blocked", "1@1")]), [asked("1")]);
        assert_eq!(look(&mut r, vec![]), [ended("1")], "out of sight");
        assert_eq!(look(&mut r, vec![activity("a", "blocked", "1@1")]), [asked("1")], "the same request");
        // Seen doing something else first: the next wait is a new one.
        assert_eq!(look(&mut r, vec![]), [ended("1")]);
        assert_eq!(look(&mut r, vec![activity("a", "working", "1@1")]), []);
        assert_eq!(look(&mut r, vec![activity("a", "blocked", "1@1")]), [asked("2")]);
        // Another process in its place: a new one too.
        assert_eq!(look(&mut r, vec![]), [ended("2")]);
        assert_eq!(look(&mut r, vec![activity("a", "blocked", "2@2")]), [asked("3")]);
        // Replaced while in sight: ended for good.
        assert_eq!(look(&mut r, vec![activity("a", "blocked", "3@3")]), [ended("3"), asked("4")]);
        assert_eq!(look(&mut r, vec![activity("a", "blocked", "2@2")]), [ended("4"), asked("5")]);
    }

    #[test]
    fn error_and_unknown_never_finish_a_turn() {
        let mut r = Reducer::default();
        let mut n = 0;
        kinds(&mut r, vec![activity("a", "working", "1@1")], &mut n);
        assert_eq!(kinds(&mut r, vec![activity("a", "error", "1@1")], &mut n), [Kind::NeedsInput]);
        assert_eq!(kinds(&mut r, vec![activity("a", "idle", "1@1")], &mut n), [Kind::InputResolved]);
        kinds(&mut r, vec![activity("a", "working", "1@1")], &mut n);
        assert_eq!(kinds(&mut r, vec![activity("a", "unknown", "1@1")], &mut n), []);
        assert_eq!(kinds(&mut r, vec![activity("a", "idle", "1@1")], &mut n), []);
    }
}
