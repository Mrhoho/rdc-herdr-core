//! What the notifier knows of each terminal here, kept from the core's own
//! events, and the agent activity it reads from them: the same activity the
//! Nearshell App computed from the same records (agent and process from the
//! foreground, status from the program's own OSC 7501 root record), except
//! that the record read is the core's active one (`status::active`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// A terminal's agent activity: metadata only, never input authority.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    /// The terminal's notification target, base64 of 32 bytes: the same
    /// digest the App uses for its core identity (`core`, address, created).
    pub target: String,
    /// The terminal's address here (`t7`).
    pub terminal: String,
    /// The agent's catalog key.
    pub agent: String,
    /// The terminal's title, or the agent's key: at most 128 bytes, no control text.
    pub title: String,
    /// The last folder of its working directory: at most 128 bytes.
    pub project: String,
    /// blocked, working, idle, done, error or unknown.
    pub status: String,
    /// The agent's process: `<pid>@<start time>`.
    pub instance: String,
}

/// The program's active 7501 record as the notifier reads it: the root, or a
/// blocked record while there is no root (`status::active`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    reported: bool,
    state: &'static str,
    /// The agent the program says it is (`unknown` when it said none, `other`
    /// for a name the catalog doesn't know).
    app: String,
}

impl Default for Root {
    fn default() -> Root {
        Root { reported: false, state: "unknown", app: "unknown".into() }
    }
}

impl Root {
    /// From a terminal record or a `status` event's data (`reported`, `status`, `records`).
    pub fn of(data: &Value) -> Root {
        let mut root = Root { reported: data["reported"] == true, ..Root::default() };
        let Some(status) = crate::status::event_active(data).filter(|_| root.reported) else {
            return root;
        };
        if let Some(word) = status["state"].as_str() {
            root.state = match word {
                "working" => "working",
                "idle" => "idle",
                "done" => "done",
                "blocked" => "blocked",
                "error" => "error",
                _ => "unknown",
            };
        }
        if let Some(app) = status["app"].as_str().filter(|a| !a.trim().is_empty()) {
            root.app = crate::agents::by_report(app).unwrap_or("other").into();
        }
        root
    }

    /// Its word for `agent`: a root that names another agent may be the
    /// previous foreground program's, so it says nothing (`unknown`).
    fn status(&self, agent: &str) -> &'static str {
        if self.app == "unknown" || self.app == agent { self.state } else { "unknown" }
    }
}

/// One terminal as the notifier keeps it.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub created_ms: u64,
    pub title: String,
    /// The start folder (`cwd` of the record).
    pub cwd: String,
    /// The foreground's agent, its process and folder, when the core named one.
    pub agent: Option<(String, String, String)>,
    pub root: Root,
}

/// What the notifier copies of a terminal while it holds the core lock:
/// these fields only; the rest is built after the lock is let go.
pub struct Copied {
    pub id: u32,
    created_ms: u64,
    title: String,
    cwd: String,
    live: bool,
    foreground: Option<crate::foreground::Foreground>,
    reported: bool,
    /// The active record.
    status: Option<crate::status::Status>,
}

impl Copied {
    pub fn of(t: &crate::terminals::Terminal) -> Copied {
        Copied {
            id: t.id(),
            created_ms: t.created_ms,
            title: t.title.clone(),
            cwd: t.cwd.clone(),
            live: t.is_live(),
            foreground: t.foreground.clone(),
            reported: t.reported,
            status: crate::status::active(t).cloned(),
        }
    }
}

impl Facts {
    /// From fields copied under the core lock.
    pub fn copied(c: &Copied) -> Facts {
        let mut facts = Facts {
            created_ms: c.created_ms,
            title: c.title.clone(),
            cwd: c.cwd.clone(),
            root: Root::of(&serde_json::json!({"reported": c.reported, "status": c.status})),
            ..Facts::default()
        };
        if c.live {
            facts.foreground(&serde_json::json!(c.foreground));
        }
        facts
    }

    /// From a whole terminal record (`created`, `restarted`).
    pub fn of(record: &Value) -> Facts {
        let mut facts = Facts {
            created_ms: record["created_ms"].as_u64().unwrap_or_default(),
            title: record["title"].as_str().unwrap_or_default().into(),
            cwd: record["cwd"].as_str().unwrap_or_default().into(),
            root: Root::of(record),
            ..Facts::default()
        };
        if record["state"] == "live" {
            facts.foreground(&record["foreground"]);
        }
        facts
    }

    /// A `foreground` event's data (or a record's): the agent with its process, or none.
    pub fn foreground(&mut self, data: &Value) {
        let text = |k: &str| data[k].as_str().map(String::from);
        self.agent = text("agent")
            .zip(text("instance"))
            .map(|(agent, instance)| (agent, instance, text("cwd").unwrap_or_default()));
    }

    /// What its program reports now (a `status` event's data). True when
    /// that changed with no agent in front: nobody watching activities saw it.
    pub fn report(&mut self, data: &Value) -> bool {
        let root = Root::of(data);
        let unseen = self.agent.is_none() && root != self.root;
        self.root = root;
        unseen
    }

    /// Its notification target.
    pub fn target(&self, core: &str, address: &str) -> String {
        crate::notify::base64(&target(core, address, self.created_ms))
    }

    /// Its activity: None without an agent in front.
    pub fn activity(&self, core: &str, address: &str) -> Option<Activity> {
        let (agent, instance, cwd) = self.agent.as_ref()?;
        let title = text(spinner_stripped(&self.title));
        let folder = [cwd.as_str(), self.cwd.as_str()]
            .into_iter()
            .find(|p| crate::platform::is_absolute_folder(p) && !p.contains('\0'));
        Some(Activity {
            target: self.target(core, address),
            terminal: address.into(),
            agent: agent.clone(),
            title: if title.is_empty() { agent.clone() } else { title },
            project: text(&folder.map(last_folder).unwrap_or_default()),
            status: self.root.status(agent).into(),
            instance: instance.clone(),
        })
    }
}

/// `TerminalAgentNotificationTarget.core`: SHA-256 of a domain and the
/// terminal's identity, each NUL-terminated.
pub fn target(core: &str, address: &str, created_ms: u64) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in ["NEARSHELL-CORE-NOTIFICATION-TARGET-V1", core, address, &created_ms.to_string()] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    hash.finalize().into()
}

/// `TerminalDisplayTitle.strippingBrailleSpinner`: a title may start with
/// animated Braille frames (U+2800–U+28FF); they go, with the whitespace
/// after them. Anything else is kept as it is.
pub fn spinner_stripped(title: &str) -> &str {
    let content = title.trim_start_matches(|c| ('\u{2800}'..='\u{28FF}').contains(&c));
    if content.len() == title.len() { title } else { content.trim_start_matches(char::is_whitespace) }
}

/// A path's last component, as `URL.lastPathComponent` has it (`/` for the root).
fn last_folder(path: &str) -> String {
    let separators = crate::platform::FOLDER_SEPARATORS;
    let trimmed = path.trim_end_matches(separators);
    if trimmed.is_empty() {
        return "/".into();
    }
    trimmed.rsplit(separators).next().unwrap_or_default().into()
}

/// Shown text: control and format characters dropped, whitespace trimmed,
/// whole characters up to 128 bytes.
pub fn text(raw: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let kept: String = raw.chars().filter(|c| !c.is_control() && !format_char(*c)).collect();
    let mut value = kept.trim().to_string();
    while value.len() > 128 {
        let last = value.grapheme_indices(true).next_back().map_or(0, |(i, _)| i);
        value.truncate(last);
    }
    value
}

/// Unicode general category Cf (format), which Foundation counts as control text.
pub(crate) fn format_char(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E | 0x200B..=0x200F
        | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD
        | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_target_is_the_apps_digest_of_the_core_identity() {
        // TerminalAgentNotificationTarget.core(coreID: "abc", address: "t7", createdMs: 1700000000000)
        let digest = target("abc", "t7", 1_700_000_000_000);
        let mut expected = Sha256::new();
        expected.update(b"NEARSHELL-CORE-NOTIFICATION-TARGET-V1\0abc\0t7\x001700000000000\0");
        assert_eq!(digest, <[u8; 32]>::from(expected.finalize()));
    }

    #[test]
    fn a_root_naming_another_agent_says_nothing() {
        let mut facts = Facts { created_ms: 1, ..Facts::default() };
        let cwd = if cfg!(windows) { r"C:\w\proj\" } else { "/w/proj/" };
        facts.foreground(&json!({"agent": "claude", "instance": "9@1", "cwd": cwd}));
        let mut status = |s: Value| {
            facts.root = Root::of(&s);
            facts.activity("c", "t1").unwrap().status
        };
        assert_eq!(status(json!({"reported": false})), "unknown", "never reported");
        assert_eq!(status(json!({"reported": true, "status": null})), "unknown", "cleared");
        assert_eq!(status(json!({"reported": true, "status": {"state": "working"}})), "working");
        assert_eq!(status(json!({"reported": true, "status": {"state": "idle", "app": "Claude Code"}})), "idle");
        assert_eq!(status(json!({"reported": true, "status": {"state": "idle", "app": "codex"}})), "unknown");
        assert_eq!(status(json!({"reported": true, "status": {"state": "idle", "app": "vim"}})), "unknown");
        assert_eq!(status(json!({"reported": true, "status": {"state": "paused"}})), "unknown");
        let a = facts.activity("c", "t1").unwrap();
        assert_eq!((a.title.as_str(), a.project.as_str()), ("claude", "proj"), "no title: the agent; the last folder");
    }

    /// The status word is the core's own (`status::active`): a blocked
    /// record stands in for a root that is absent, and only then.
    #[test]
    fn a_blocked_record_counts_while_the_root_is_absent() {
        let mut facts = Facts { created_ms: 1, ..Facts::default() };
        facts.foreground(&json!({"agent": "claude", "instance": "9@1"}));
        let mut status = |status: Value, records: Value| {
            facts.root = Root::of(&json!({"reported": true, "status": status, "records": records}));
            facts.activity("c", "t1").unwrap().status
        };
        let trust = json!({"state": "blocked", "kind": "permission"});
        assert_eq!(status(Value::Null, json!({"startup/trust": trust})), "blocked");
        assert_eq!(status(Value::Null, json!({"sub": {"state": "error"}})), "unknown", "an error record does not");
        assert_eq!(status(json!({"state": "working"}), json!({"startup/trust": trust})), "working", "the root wins");
        let other = json!({"state": "blocked", "app": "codex"});
        assert_eq!(status(Value::Null, json!({"startup/trust": other})), "unknown", "another agent's");

        // The same from a terminal read under the core lock.
        let mut reg = crate::terminals::Registry::default();
        let new = crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() };
        let id = reg.create(new, 0).unwrap();
        let t = reg.terminals.get_mut(&id).unwrap();
        t.reported = true;
        t.records.insert("startup/trust".into(), serde_json::from_value(trust).unwrap());
        let mut copied = Facts::copied(&Copied::of(t));
        copied.foreground(&json!({"agent": "claude", "instance": "9@1"}));
        assert_eq!(copied.activity("c", "t1").unwrap().status, "blocked");
    }

    #[test]
    fn shown_text_drops_control_and_format_and_keeps_whole_characters() {
        assert_eq!(text("  a\u{7}b\u{200B}c\u{202E}\n "), "abc");
        let long = "é".repeat(100);
        assert_eq!(text(&long).len(), 128);
        let flags = "🇨🇳".repeat(20); // 8 bytes a flag
        assert_eq!(text(&flags), "🇨🇳".repeat(16));
        assert_eq!(last_folder("/"), "/");
        assert_eq!(last_folder("/a/b"), "b");
    }

    #[test]
    fn a_project_is_the_last_folder_of_a_folder_this_system_calls_absolute() {
        let (folder, other) = if cfg!(windows) { (r"C:\Users\a\proj\", "/a/b") } else { ("/a/proj/", r"C:\a\b") };
        let mut facts = Facts { cwd: other.into(), ..Facts::default() };
        facts.foreground(&serde_json::json!({"agent": "claude", "instance": "1@1", "cwd": folder}));
        assert_eq!(facts.activity("c", "t1").unwrap().project, "proj");
        facts.foreground(&serde_json::json!({"agent": "claude", "instance": "1@1", "cwd": other}));
        assert_eq!(facts.activity("c", "t1").unwrap().project, "", "not absolute here");
    }
}
