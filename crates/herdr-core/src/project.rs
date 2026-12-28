//! Which project a terminal works in (Nearshell): the Git working tree its
//! folder is in and the branch checked out there, read from the file system
//! alone. No program is run and nothing is opened but three small files: a
//! `.git` that is a file, and `HEAD` and `commondir` in the folder it or a
//! `.git` folder names. What they say is somebody's text: it is read up to a
//! limit and parsed strictly, and only a folder that is there, a branch name
//! and eight digits of a commit ever come of it.
//!
//! Looks may wait on a drive (`look`), so they run on threads of their own
//! and never on the sampler that asks for them: it takes what is known, and
//! hears the rest a round later.

use crate::files::disk::Disk;
use crate::runtime::Core;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

mod look;
use look::Stamp;

/// The project a terminal works in.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// The repository's working tree: the same for every linked worktree of
    /// one repository (its main working tree). A linked worktree of a bare
    /// repository, and a submodule, name their own.
    pub root: String,
    /// The branch checked out where the terminal works; absent when HEAD is
    /// detached or says nothing this core takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// A detached HEAD's commit: its first eight digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// In a linked worktree: that worktree's own root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

impl Project {
    /// Whether `folder` is in the working tree this was found for, going by
    /// the names alone.
    pub(crate) fn holds(&self, folder: &str) -> bool {
        let tree = self.worktree.as_deref().unwrap_or(&self.root);
        let same = |at: &Path| at.to_str().is_some_and(|at| crate::platform::same_folder(at, tree));
        // A name that goes back up says nothing of where it ends.
        let up = Path::new(folder).components().any(|part| part == std::path::Component::ParentDir);
        !up && Path::new(folder).ancestors().any(same)
    }
}

/// A folder a live terminal is in has its HEAD looked at this often (one
/// call), and is looked at whole this often (a call a folder up to its
/// repository, and HEAD read): a repository made or removed shows by then.
const HEAD_EVERY: Duration = Duration::from_secs(2);
const WHOLE_EVERY: Duration = Duration::from_secs(30);
/// A folder whose look could not be finished is tried again after this long.
const AGAIN: Duration = Duration::from_secs(10);
/// A folder no live terminal is in any more is forgotten after this long.
const KEEP: Duration = Duration::from_secs(60);
/// Folders remembered at most; past it, only those in use.
const MOST: usize = 1024;
/// How long a round's looks wait for a thread, and then for the drive.
const PLACE: Duration = Duration::from_secs(1);
const LIMIT: Duration = Duration::from_secs(3);

/// Looks, two at once at most: a drive that answers none of them costs these
/// threads and nothing else.
static LOOKS: Disk = Disk::new(2);

/// What a look at a folder found.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct Found {
    pub project: Option<Project>,
    /// Its repository's HEAD, and how that file was: a branch change shows there.
    head: Option<(PathBuf, Option<Stamp>)>,
}

/// The project a folder is in, the top of the working tree there, and where
/// in that the folder is. May block.
pub(crate) fn around(folder: &str) -> io::Result<Option<(Project, String, String)>> {
    let Some(project) = look::look(folder, look::home().as_deref())?.project else { return Ok(None) };
    let root = project.worktree.clone().unwrap_or_else(|| project.root.clone());
    Ok(look::within(folder, &root)?.map(|within| (project, root, within)))
}

/// One line of a marker file.
fn line(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    let text = text.strip_suffix('\r').unwrap_or(text);
    (!text.is_empty() && !text.contains(['\n', '\r', '\0'])).then_some(text)
}

/// Where a `.git` file says the repository's folder is.
fn pointer(bytes: &[u8]) -> Option<&str> {
    line(bytes)?.strip_prefix("gitdir: ").filter(|to| !to.is_empty())
}

/// What `HEAD` says: a branch, or the first digits of a commit.
fn head(bytes: &[u8]) -> (Option<String>, Option<String>) {
    let Some(text) = line(bytes) else { return (None, None) };
    if let Some(name) = text.strip_prefix("ref: refs/heads/") {
        return (branch_name(name).then(|| name.into()), None);
    }
    let digits = matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (None, digits.then(|| text[..8].into()))
}

/// A name Git itself takes for a branch, short enough and fit to show.
fn branch_name(name: &str) -> bool {
    let unfit = |c: char| c <= ' ' || c.is_control() || crate::notify::facts::format_char(c) || "~^:?*[\\".contains(c);
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('/')
        && !name.ends_with(['/', '.'])
        && !["..", "//", "@{"].iter().any(|bad| name.contains(bad))
        && !name.chars().any(unfit)
        && !name.split('/').any(|part| part.starts_with('.') || part.ends_with(".lock"))
}

/// What to find out about a folder.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ask {
    Whole(String),
    /// Whether its HEAD is still as it was; whole when it is not.
    Head(String, PathBuf, Option<Stamp>),
}

/// What came of an ask.
#[derive(Debug, PartialEq)]
pub(crate) enum Answer {
    Found(Found),
    /// Its HEAD is as it was.
    Same,
    /// The look could not be finished.
    Failed,
    /// Not looked at: another took the time there was.
    Unreached,
}

impl Ask {
    fn folder(&self) -> &str {
        match self {
            Ask::Whole(folder) | Ask::Head(folder, ..) => folder,
        }
    }

    /// The answer, on a thread that may wait. None: nothing changed.
    fn answer(&self, home: Option<&Path>) -> io::Result<Option<Found>> {
        if let Ask::Head(_, at, was) = self
            && look::stamp_of(at)? == *was
        {
            return Ok(None);
        }
        look::look(self.folder(), home).map(Some)
    }
}

struct Known {
    /// None until a look at it was finished: nothing is known of it.
    found: Option<Found>,
    /// When the first look at it came back.
    since: Instant,
    /// When it is looked at again: its HEAD only, and whole.
    head_at: Instant,
    whole_at: Instant,
    used: Instant,
}

/// The projects of the folders terminals are in, kept between looks.
#[derive(Default)]
pub(crate) struct Projects {
    known: HashMap<String, Known>,
    /// Looks are out: no others start until they are back.
    out: bool,
    /// Looks that could not be finished, and when that was last said.
    failed: u64,
    said: Option<Instant>,
}

impl Projects {
    /// `folder`'s project if a look at it was ever finished: `Some(None)` is
    /// in none. A look that failed or was not reached tells nothing.
    pub(crate) fn known(&self, folder: &str) -> Option<Option<&Project>> {
        self.known.get(folder)?.found.as_ref().map(|found| found.project.as_ref())
    }

    /// The looks due now for the folders in use; none while others are out.
    pub(crate) fn due(&mut self, folders: &[&str], now: Instant) -> Vec<Ask> {
        for folder in folders {
            if let Some(known) = self.known.get_mut(*folder) {
                known.used = now;
            }
        }
        self.known.retain(|_, known| now < known.used + KEEP);
        if self.known.len() > MOST {
            self.known.retain(|_, known| known.used == now);
        }
        if self.out {
            return Vec::new();
        }
        let mut asks: Vec<Ask> = Vec::new();
        for folder in folders {
            let ask = match self.known.get(*folder) {
                Some(known) if now < known.whole_at => match known.found.as_ref().and_then(|f| f.head.as_ref()) {
                    Some((at, was)) if known.head_at <= now => Ask::Head((*folder).into(), at.clone(), *was),
                    _ => continue,
                },
                _ => Ask::Whole((*folder).into()),
            };
            if !asks.iter().any(|a| a.folder() == *folder) {
                asks.push(ask);
            }
        }
        self.out = !asks.is_empty();
        asks
    }

    /// The looks are back. One that was not finished or not reached leaves
    /// what was known, and its folder is tried again. A folder no look was
    /// finished at for as long as a whole look is apart counts as in no
    /// project until one is: what its terminals had is not shown for it any
    /// longer. The line to log, if any: a count, at most once a minute.
    pub(crate) fn took(&mut self, answers: Vec<(Ask, Answer)>, now: Instant) -> Option<String> {
        self.out = false;
        for (ask, answer) in answers {
            let unknown = Known { found: None, since: now, head_at: now, whole_at: now, used: now };
            let known = self.known.entry(ask.folder().into()).or_insert(unknown);
            known.head_at = now + HEAD_EVERY;
            match answer {
                Answer::Found(found) => {
                    known.found = Some(found);
                    known.whole_at = now + WHOLE_EVERY;
                }
                Answer::Same => {}
                Answer::Failed => {
                    self.failed += 1;
                    (known.head_at, known.whole_at) = (now + AGAIN, now + AGAIN);
                }
                Answer::Unreached => known.whole_at = now,
            }
            if known.found.is_none() && now >= known.since + WHOLE_EVERY {
                known.found = Some(Found::default());
            }
        }
        let due = self.failed > 0 && self.said.is_none_or(|at| now >= at + Duration::from_secs(60));
        due.then(|| {
            self.said = Some(now);
            format!("core: project_looks_failed count={}", std::mem::take(&mut self.failed))
        })
    }
}

type Looked = Vec<(Ask, Answer)>;

/// What the sampler keeps of projects from one round to the next.
pub(crate) struct Watched {
    projects: Projects,
    /// The looks that are out.
    back: Option<oneshot::Receiver<Looked>>,
    /// Answers an ask on a thread that may wait; tests hang it.
    answer: fn(&Ask, Option<&Path>) -> io::Result<Option<Found>>,
}

impl Default for Watched {
    fn default() -> Watched {
        Watched { projects: Projects::default(), back: None, answer: Ask::answer }
    }
}

#[cfg(test)]
impl Watched {
    /// Looks answered by `answer`, which finds what `found` makes of a project.
    pub(crate) fn answered_by(answer: fn(&Ask, Option<&Path>) -> io::Result<Option<Found>>) -> Watched {
        Watched { answer, ..Watched::default() }
    }
}

#[cfg(test)]
pub(crate) fn found(project: Project) -> Found {
    Found { project: Some(project), head: None }
}

/// The project of a terminal that had `had` and is in a folder of which this
/// much is known (None: it is in no folder). Of a folder no look was finished
/// at, nothing is known: what the terminal had stands while that folder is in
/// the same working tree, and no project is told for a folder elsewhere,
/// rather than the one of the folder it left. A repository inside that tree
/// shows as the one around it until it is looked at: clearing there would
/// blank the project at every folder of one repository a terminal enters.
fn standing(had: Option<&Project>, folder: Option<(&str, Option<Option<&Project>>)>) -> Option<Project> {
    match folder? {
        (_, Some(known)) => known.cloned(),
        (folder, None) => had.filter(|had| had.holds(folder)).cloned(),
    }
}

impl Core {
    /// Every live terminal's `project`, as far as it is known, with an event
    /// on each change; starts the looks that are due. Waits for nothing.
    pub(crate) fn sample_projects(&self, watch: &mut Watched) {
        let now = Instant::now();
        let back = watch.back.as_mut().map(oneshot::Receiver::try_recv);
        if let Some(back) = back.filter(|back| !matches!(back, Err(oneshot::error::TryRecvError::Empty))) {
            watch.back = None;
            if let Some(line) = watch.projects.took(back.unwrap_or_default(), now) {
                eprintln!("{line}");
            }
        }
        let mut st = self.lock();
        let live = st.reg.terminals.values().filter(|t| t.is_live());
        let folders: Vec<(u32, Option<String>)> = live.map(|t| (t.id(), t.folder_reported().map(Into::into))).collect();
        let names: Vec<&str> = folders.iter().filter_map(|(_, folder)| folder.as_deref()).collect();
        let asks = watch.projects.due(&names, now);
        let mut changed = false;
        for (id, folder) in &folders {
            let Some(t) = st.reg.terminals.get_mut(id) else { continue };
            let project = standing(t.project.as_ref(), folder.as_deref().map(|f| (f, watch.projects.known(f))));
            if t.project == project {
                continue;
            }
            t.project = project.clone();
            changed = true;
            self.emit(&mut st, "project", *id, serde_json::json!({"project": project}));
        }
        drop(st);
        if changed {
            self.save_soon();
        }
        if asks.is_empty() {
            return;
        }
        let (tx, rx) = oneshot::channel();
        watch.back = Some(rx);
        let answer = watch.answer;
        tokio::spawn(async move {
            let home = std::sync::OnceLock::new();
            let look = move |ask: &Ask| answer(ask, home.get_or_init(look::home).as_deref());
            let looked = LOOKS.each(PLACE, LIMIT, asks.clone(), look).await.unwrap_or_default();
            let mut looked = looked.into_iter();
            let mut stuck = false;
            let answers = asks.into_iter().map(|ask| {
                let answer = match looked.next().flatten() {
                    Some(Ok(Some(found))) => Answer::Found(found),
                    Some(Ok(None)) => Answer::Same,
                    Some(Err(_)) => Answer::Failed,
                    // The first that did not come back held up the rest.
                    None if !std::mem::replace(&mut stuck, true) => Answer::Failed,
                    None => Answer::Unreached,
                };
                (ask, answer)
            });
            let _ = tx.send(answers.collect());
        });
    }
}

#[cfg(test)]
mod tests;
