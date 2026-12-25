//! A terminal as a list shows it (Nearshell): what `layout.get` adds when
//! asked for `terminals`, and all a watch connection learns of one. Built
//! field by field, so a fact added to the record is not told here unless it
//! is added here too: nothing a program printed or was started with.
use super::*;
use schemars::JsonSchema;
use serde::Serialize;

/// The labels told: the name the app gave a terminal it made.
const LABELS: &[&str] = &["nearshell.displayName"];

/// A terminal's entry among `terminals`: these facts of its record, under
/// the names they have there.
#[derive(Serialize, JsonSchema, Debug, PartialEq)]
pub struct Listed {
    pub address: String,
    pub created_ms: u64,
    /// `live` or `finished`.
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Of its labels, `nearshell.displayName` alone.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// The folder it started in.
    pub cwd: String,
    /// Where its program works now; absent once it finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground: Option<ListedFront>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::project::Project>,
}

/// Of what runs in front, its folder alone.
#[derive(Serialize, JsonSchema, Debug, PartialEq)]
pub struct ListedFront {
    pub cwd: String,
}

/// Every terminal here, oldest first.
pub(super) fn listed(reg: &crate::terminals::Registry) -> Vec<Listed> {
    let entry = |t: &Terminal| Listed {
        address: t.address.clone(),
        created_ms: t.created_ms,
        state: t.state.clone(),
        name: t.name.clone(),
        labels: t
            .labels
            .iter()
            .filter(|(key, _)| LABELS.contains(&key.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        cwd: t.cwd.clone(),
        foreground: t.foreground.as_ref().map(|front| ListedFront { cwd: front.cwd.clone() }),
        project: t.project.clone(),
    };
    let mut all: Vec<Listed> = reg.terminals.values().map(entry).collect();
    all.sort_by_key(|t| t.created_ms);
    all
}
