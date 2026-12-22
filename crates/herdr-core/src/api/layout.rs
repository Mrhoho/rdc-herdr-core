use super::*;
use crate::layout::edit::{Conflict, Edit, Operation};
use crate::layout::model::{Document, Error, Identity, Unplaced};
use crate::layout::store::{APP_DOCUMENT, FollowError, Layout};
use crate::paths::{read_state, write_atomic};
use crate::runtime::State;
use std::collections::HashSet;
use std::path::Path;

const FILE: &str = "layout.json";
const EDITS_MAX: usize = 64;

/// The layout at startup: `layout.json`, then the app's document if the
/// layout still follows it. A file that does not read is set aside.
pub(crate) fn load(state: &Path, core_id: &str, docs: &BTreeMap<String, DocGetResult>) -> Layout {
    let path = state.join(FILE);
    let mut layout: Layout = read_state(&path).unwrap_or_else(|_| {
        let _ = writeln!(io::stderr(), "core: cannot load the layout, starting empty");
        if std::fs::rename(&path, state.join("layout.json.bad")).is_err() {
            let _ = writeln!(io::stderr(), "core: cannot set the unreadable layout aside");
        }
        Layout::default()
    });
    let kept_here = layout.keep_here(core_id);
    let app = docs.get(APP_DOCUMENT).cloned().unwrap_or_default();
    match layout.follow(core_id, &app.value, app.version) {
        Ok(false) if !kept_here => {}
        Ok(_) => {
            if write_atomic(&path, &serde_json::to_vec(&layout).expect("layout serializes")).is_err() {
                let _ = writeln!(io::stderr(), "core: cannot save the layout");
            }
        }
        Err(e) => refused(e),
    }
    layout
}

/// The app wrote its layout document: the layout follows it, unless a
/// layout call has changed the layout here.
pub(crate) fn follow(core: &Core, st: &mut State) {
    let app = st.docs.get(APP_DOCUMENT).cloned().unwrap_or_default();
    let mut next = st.layout.clone();
    match next.follow(&core.info.id, &app.value, app.version) {
        Ok(true) => {
            if save(core, st, next).is_err() {
                let _ = writeln!(io::stderr(), "core: cannot save the layout");
            }
        }
        // Read: the same version is not tried again.
        Ok(false) => st.layout.followed = next.followed,
        Err(e) => {
            st.layout.followed = next.followed;
            refused(e);
        }
    }
}

fn refused(e: FollowError) {
    let why = match e {
        FollowError::Incompatible => "incompatible",
        FollowError::Invalid => "invalid",
    };
    let _ = writeln!(io::stderr(), "core: layout not taken from the app's document: {why}");
}

/// Writes `next` as a new version of the layout, or leaves everything as it was.
fn save(core: &Core, st: &mut State, next: Layout) -> Result<(), RpcError> {
    save_owned(core, st, next, false)
}

/// As `save`; `owners_moved`: who owns what changed too.
fn save_owned(core: &Core, st: &mut State, mut next: Layout, owners_moved: bool) -> Result<(), RpcError> {
    next.version = st.layout.version.checked_add(1).ok_or_else(|| RpcError::internal("layout version exhausted"))?;
    write(core, st, next)?;
    // Spaces that are gone are no one's.
    let State { owners, layout, .. } = st;
    let dropped = owners.keep(|s| layout.doc.spaces.iter().any(|space| space.id == s));
    let version = st.layout.version;
    core.layout_event(st, version);
    // A terminal may now be in another Space, and so another's to size.
    if owners_moved || dropped || ownership_in_play(st) {
        resize_for_owners(core, st);
    }
    Ok(())
}

/// Whether anyone's typing is checked now: a device owns a Space, or a
/// connection acting for one views a terminal.
fn ownership_in_play(st: &State) -> bool {
    !st.owners.is_empty() || st.viewers.values().flatten().any(|v| v.conn.declared.get().is_some())
}

/// Each terminal takes the size of a viewer that may type into it.
fn resize_for_owners(core: &Core, st: &mut State) {
    core.resize_for_owners(st);
}

/// Writes `next` and makes it the layout, as it is (no new version).
fn write(core: &Core, st: &mut State, next: Layout) -> Result<(), RpcError> {
    let bytes = serde_json::to_vec(&next).expect("layout serializes");
    write_atomic(&core.paths.state.join(FILE), &bytes)
        .map_err(|e| RpcError::internal(format!("cannot save the layout: {}", e.kind())))?;
    st.layout = next;
    Ok(())
}

/// Live terminals here that no pane shows and none is closing.
pub(crate) fn unplaced(core: &Core, st: &State) -> Vec<Unplaced> {
    let taken: HashSet<&Identity> = st.layout.doc.identities().into_iter().chain(&st.layout.closing).collect();
    let here = st.reg.terminals.values().filter(|t| t.is_live()).map(|t| Identity {
        core_id: core.info.id.clone(),
        address: t.address.clone(),
        created_ms: t.created_ms,
    });
    here.filter(|i| !taken.contains(i)).map(|identity| Unplaced { identity, effect: None }).collect()
}

fn result(core: &Core, st: &State) -> LayoutResult {
    LayoutResult {
        version: st.layout.version,
        spaces: st.layout.doc.spaces.clone(),
        unplaced: unplaced(core, st).into_iter().map(|u| u.identity).collect(),
        owners: st.owners.list(),
        caller: None,
    }
}

pub(super) async fn layout_get(core: Ctx<'_>, _: Empty) -> Result<LayoutResult, RpcError> {
    let caller = core.declared().map(|d| d.device.clone());
    let st = core.lock();
    Ok(LayoutResult { caller, ..result(core, &st) })
}

/// Layout calls change the layout here only once it no longer follows an
/// app's document: before, the app does, and a change here would part ways
/// with it. With no app document ever written, there is nothing to follow.
fn editable(st: &State) -> Result<(), RpcError> {
    if st.layout.owned || st.layout.followed == 0 {
        return Ok(());
    }
    Err(RpcError::new(
        "following",
        "the layout follows the app's layout document",
        "the app takes the layout over with layout.own",
    ))
}

/// The app takes the layout over from its document, as it stands now.
pub(super) async fn layout_own(core: Ctx<'_>, _: Empty) -> Result<LayoutResult, RpcError> {
    let mut st = core.lock();
    if !st.layout.owned {
        let app = st.docs.get(APP_DOCUMENT).cloned().unwrap_or_default();
        if !app.value.is_null() {
            crate::layout::store::check_app(&core.info.id, &app.value).map_err(|_| {
                RpcError::new(
                    "incompatible",
                    "the app's layout document is not one this core can take",
                    "write a valid document, or start from an empty one",
                )
            })?;
        }
        let mut next = st.layout.clone();
        next.follow(&core.info.id, &app.value, app.version).map_err(|_| RpcError::internal("app document changed"))?;
        next.owned = true;
        save(core, &mut st, next)?;
        core.layout_due.notify_one();
    }
    Ok(result(core, &st))
}

pub(super) async fn layout_apply(core: Ctx<'_>, p: LayoutApplyParams) -> Result<LayoutResult, RpcError> {
    if p.edits.is_empty() || p.edits.len() > EDITS_MAX {
        return Err(RpcError::invalid_params(format!("give 1 to {EDITS_MAX} edits")));
    }
    let mut st = core.lock();
    editable(&st)?;
    let mut doc = st.layout.doc.clone();
    let mut pool = unplaced(core, &st);
    let mut changed = false;
    let mut new_spaces = Vec::new();
    for (i, mut edit) in p.edits.into_iter().enumerate() {
        edit.fix_ids().map_err(|_| RpcError::invalid_params(format!("edit {i}: ids are UUIDs")))?;
        if done(&doc, &edit) {
            continue;
        }
        if let Operation::NewSpace { space, .. } = &edit.operation {
            new_spaces.push(space.clone());
        }
        match edit.apply(&mut doc, &mut pool) {
            Ok(Ok(())) => changed = true,
            Ok(Err(Conflict)) => {
                return Err(RpcError::new(
                    "conflict",
                    format!("edit {i} does not match the layout now"),
                    "read layout.get and retry",
                ));
            }
            Err(e) => return Err(refusal(i, e)),
        }
    }
    if changed {
        Layout::fits(&doc).map_err(|e| refusal(0, e))?;
        let next = Layout { doc, owned: true, ..st.layout.clone() };
        save_created(core, &mut st, next, &new_spaces)?;
    }
    Ok(result(core, &st))
}

/// Saves `next`, the Spaces a device created in it (and still there) that
/// device's.
fn save_created(call: Ctx<'_>, st: &mut State, next: Layout, created: &[String]) -> Result<(), RpcError> {
    if let Some(d) = call.declared() {
        let now = crate::platform::clock_ms();
        for space in created.iter().filter(|s| next.doc.spaces.iter().any(|x| &x.id == *s)) {
            st.owners.take(space, Some(&d.device), now);
        }
    }
    let saved = save(call, st, next);
    if saved.is_err() {
        let State { owners, layout, .. } = st;
        owners.keep(|s| layout.doc.spaces.iter().any(|space| space.id == s));
    }
    saved
}

fn refusal(i: usize, e: Error) -> RpcError {
    match e {
        Error::Invalid => RpcError::invalid_params(format!("edit {i} breaks the layout's rules")),
        Error::Capacity => RpcError::new("capacity", format!("edit {i} makes the layout too big"), "close panes first"),
    }
}

/// A creation whose new pane already shows its terminal: a retry of one
/// that was applied.
fn done(doc: &Document, edit: &Edit) -> bool {
    let (pane, identity) = match &edit.operation {
        Operation::NewSpace { pane, identity, .. } | Operation::NewTab { pane, identity, .. } => (pane, identity),
        Operation::Split { new_pane, identity, .. } => (new_pane, identity),
        _ => return false,
    };
    doc.spaces
        .iter()
        .flat_map(|s| &s.tabs)
        .any(|t| t.root.node(pane).is_some_and(|n| n.terminal.as_ref() == Some(identity)))
}

/// The label that ties a terminal to the pane it was started for.
pub(crate) const PANE_LABEL: &str = "nearshell.pane";

pub(super) async fn layout_create(core: Ctx<'_>, p: LayoutCreateParams) -> Result<LayoutResult, RpcError> {
    let LayoutCreateParams { mut edit, mut run } = p;
    run.new_space = false;
    edit.fix_ids().map_err(|_| RpcError::invalid_params("ids are UUIDs"))?;
    let Some((pane, _)) = edit.created() else {
        return Err(RpcError::invalid_params("create takes a newSpace, newTab or split edit"));
    };
    let pane = pane.to_string();
    here(core, run.on.as_deref())?;
    let target = core.info.id.clone();
    let found = {
        let mut st = core.lock();
        if shows(&st.layout.doc, &pane) {
            return Ok(result(core, &st));
        }
        editable(&st)?;
        // Where it goes must still be there before anything starts.
        possible(core, &st, &edit)?;
        let found = labelled(&st, &target, &pane)?;
        // A retry after its pane was closed: its terminal is ending.
        if closed(&st, &target, &pane) {
            return Err(conflict("this pane was closed"));
        }
        if !st.layout_creating.insert(pane.clone()) {
            return Err(conflict("another call is creating this pane"));
        }
        found
    };
    let _creating = Creating(core, pane.clone());
    let identity = match found {
        Some(identity) => identity,
        None => {
            run.wait = false;
            run.on = None;
            run.labels.push(Label(PANE_LABEL.into(), pane.clone()));
            if run.parent.is_none() {
                run.no_parent = true;
            }
            let started = super::terminal_run(core, run).await?;
            let Public(t) = started.terminal;
            Identity { core_id: target, address: t.address, created_ms: t.created_ms }
        }
    };
    show(core, edit, identity)
}

/// Whether `edit`, a creation, fits the layout now, whatever terminal it shows.
fn possible(core: &Core, st: &State, edit: &Edit) -> Result<(), RpcError> {
    let probe = Identity { core_id: core.info.id.clone(), address: "t1".into(), created_ms: u64::MAX };
    let mut trial = edit.clone();
    *trial.created().expect("a creation").1 = probe.clone();
    let mut doc = st.layout.doc.clone();
    match trial.apply(&mut doc, &mut vec![Unplaced { identity: probe, effect: None }]) {
        Ok(Ok(())) => Layout::fits(&doc).map_err(|e| refusal(0, e)),
        Ok(Err(Conflict)) => Err(conflict("the edit does not match the layout now")),
        Err(e) => Err(refusal(0, e)),
    }
}

/// `terminal.run` with `new_space`: the edit that will show its terminal in
/// a Space of its own, named after its folder. The run gets the new pane's
/// label, so what it starts joins its tab.
pub(super) fn plan_space(core: Ctx<'_>, run: &mut RunParams) -> Result<Edit, RpcError> {
    let pane = new_uuid();
    let edit = Edit {
        operation: Operation::NewSpace {
            space: new_uuid(),
            name: String::new(),
            tab: new_uuid(),
            tab_name: String::new(),
            pane: pane.clone(),
            identity: Identity::default(),
        },
        expected: Vec::new(),
        insert_after_tab: None,
        move_before: None,
        automatic_space_name: None,
        zoom_new_pane: None,
    };
    let st = core.lock();
    editable(&st)?;
    possible(core, &st, &edit)?;
    run.labels.push(Label(PANE_LABEL.into(), pane));
    Ok(edit)
}

/// Shows the terminal a run started as `plan_space` planned, unless it has
/// ended already.
pub(super) fn show_started(core: Ctx<'_>, edit: Edit, t: &Terminal) -> Result<(), RpcError> {
    if !core.lock().reg.terminals.get(&t.id()).is_some_and(|t| t.is_live()) {
        return Ok(());
    }
    let identity = Identity { core_id: core.info.id.clone(), address: t.address.clone(), created_ms: t.created_ms };
    show(core, edit, identity).map(|_| ())
}

/// Applies `edit`, a creation, with the terminal started for it.
fn show(core: Ctx<'_>, mut edit: Edit, identity: Identity) -> Result<LayoutResult, RpcError> {
    let mut st = core.lock();
    *edit.created().expect("a creation").1 = identity.clone();
    // Closed or taken by another pane meanwhile: it is not this pane's to show.
    if st.layout.closing.contains(&identity) {
        return Err(conflict("this pane was closed"));
    }
    if st.layout.doc.identities().contains(&&identity) {
        return Err(conflict("its terminal is shown in another pane"));
    }
    let mut doc = st.layout.doc.clone();
    let mut pool = unplaced(core, &st);
    if !pool.iter().any(|u| u.identity == identity) {
        pool.push(Unplaced { identity, effect: None });
    }
    match edit.apply(&mut doc, &mut pool) {
        Ok(Ok(())) => {
            Layout::fits(&doc).map_err(|e| refusal(0, e))?;
            let next = Layout { doc, owned: true, ..st.layout.clone() };
            let created: Vec<String> = match &edit.operation {
                Operation::NewSpace { space, .. } => vec![space.clone()],
                _ => Vec::new(),
            };
            save_created(core, &mut st, next, &created)?;
            Ok(result(core, &st))
        }
        Ok(Err(Conflict)) => Err(conflict("the layout changed while the terminal started; it is unplaced")),
        Err(e) => Err(refusal(0, e)),
    }
}

fn conflict(message: &str) -> RpcError {
    RpcError::new("conflict", message, "read layout.get and retry")
}

/// A pane id taken for a starting terminal until the call ends, however it ends.
struct Creating<'a>(&'a Core, String);

impl Drop for Creating<'_> {
    fn drop(&mut self) {
        self.0.lock().layout_creating.remove(&self.1);
    }
}

/// A layout shows this core's terminals: a run goes nowhere else (`nhc -m`
/// reaches another machine's core and its layout).
fn here(core: &Core, on: Option<&str>) -> Result<(), RpcError> {
    match on.filter(|on| *on != core.info.id && *on != core.info.name) {
        None => Ok(()),
        Some(_) => Err(RpcError::invalid_params("a layout shows this core's terminals only")
            .with_hint(format!("for another machine's: {CLI_NAME} -m <machine> space new"))),
    }
}

fn shows(doc: &Document, pane: &str) -> bool {
    doc.spaces.iter().flat_map(|s| &s.tabs).any(|t| t.root.node(pane).is_some())
}

/// Whether a terminal started for `pane` on `target` (this core) is
/// closing: the pane was closed, though its terminal may not have ended yet
/// (or has, and is not yet removed).
fn closed(st: &State, target: &str, pane: &str) -> bool {
    st.reg
        .terminals
        .values()
        .filter(|t| t.labels.get(PANE_LABEL).is_some_and(|p| p == pane))
        .map(|t| Identity { core_id: target.into(), address: t.address.clone(), created_ms: t.created_ms })
        .any(|i| st.layout.closing.contains(&i))
}

/// The live terminal on `target` (this core) already started for `pane`, if any.
fn labelled(st: &State, target: &str, pane: &str) -> Result<Option<Identity>, RpcError> {
    let mut found: Vec<Identity> = st
        .reg
        .terminals
        .values()
        .filter(|t| t.is_live() && t.labels.get(PANE_LABEL).is_some_and(|p| p == pane))
        .map(|t| Identity { core_id: target.into(), address: t.address.clone(), created_ms: t.created_ms })
        .collect();
    match found.len() {
        0 | 1 => Ok(found.pop()),
        _ => Err(RpcError::internal("several terminals were started for this pane")),
    }
}

pub(super) async fn layout_close(core: Ctx<'_>, mut p: LayoutCloseParams) -> Result<LayoutResult, RpcError> {
    let mut ids = [p.panes, p.tabs, p.spaces].concat();
    if ids.len() + p.terminals.len() > 256 {
        return Err(RpcError::invalid_params("close at most 256 things at once"));
    }
    ids.iter_mut()
        .chain(p.expected.iter_mut().map(|e| &mut e.id))
        .try_for_each(|id| crate::layout::model::fix_id(id))
        .map_err(|_| RpcError::invalid_params("ids are UUIDs"))?;
    let mut st = core.lock();
    editable(&st)?;
    // A tab that changed since the caller looked is not closed blind; one
    // already gone is closed.
    if p.expected.iter().any(|e| st.layout.doc.tab(&e.id).is_some_and(|t| t.generation != e.generation)) {
        return Err(conflict("a tab changed since it was read"));
    }
    let mut gone: Vec<Identity> = st
        .layout
        .doc
        .spaces
        .iter()
        .flat_map(|s| s.tabs.iter().map(move |t| (s, t)))
        .flat_map(|(s, t)| {
            let whole = ids.contains(&s.id) || ids.contains(&t.id);
            let mut picked = vec![];
            leaves(&t.root, whole, &ids, &mut picked);
            picked
        })
        .collect();
    // Unplaced terminals: one a pane shows now is not closed from here; one
    // already gone is closed.
    if !p.terminals.is_empty() {
        let placed = st.layout.doc.identities();
        if p.terminals.iter().any(|t| placed.contains(&t)) {
            return Err(conflict("a terminal is shown in a pane now"));
        }
        let pool = unplaced(core, &st);
        gone.extend(p.terminals.into_iter().filter(|t| pool.iter().any(|u| &u.identity == t)));
    }
    gone.retain(|i| !st.layout.closing.contains(i));
    if !gone.is_empty() {
        let mut next = st.layout.clone();
        next.doc.close(&gone.iter().collect()).map_err(|e| refusal(0, e))?;
        next.closing.extend(gone);
        next.owned = true;
        save(core, &mut st, next)?;
        core.layout_due.notify_one();
    }
    Ok(result(core, &st))
}

/// The terminals of a tab's panes named in `ids` (every one when `whole`).
fn leaves(n: &crate::layout::model::Node, whole: bool, ids: &[String], out: &mut Vec<Identity>) {
    match &n.terminal {
        Some(t) if whole || ids.contains(&n.id) => out.push(t.clone()),
        Some(_) => {}
        None => n.children.iter().for_each(|c| leaves(c, whole, ids, out)),
    }
}

/// Keeps the layout in step with the terminals and finishes closes, in the
/// background: now, after terminals change (a burst at once), and every
/// 30 s. Closes run as a task of their own, one pass at a time.
pub(crate) fn start_upkeep(core: &Arc<Core>) {
    let core = core.clone();
    tokio::spawn(async move {
        let closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        loop {
            reconcile(&core);
            unplaced_changed(&core);
            if !core.lock().layout.closing.is_empty() && !closing.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let (core, closing) = (core.clone(), closing.clone());
                tokio::spawn(async move {
                    // Over however the pass ends, so the next one can run.
                    struct Pass(Arc<std::sync::atomic::AtomicBool>);
                    impl Drop for Pass {
                        fn drop(&mut self) {
                            self.0.store(false, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    let pass = Pass(closing);
                    let call = Call { core: &core, conn: None, plain: None };
                    let passed = finish_closes(&call).await;
                    drop(pass);
                    // Closes that came during the pass go next.
                    if core.lock().layout.closing.iter().any(|i| !passed.contains(i)) {
                        core.layout_due.notify_one();
                    }
                });
            }
            let wait = {
                let mut st = core.lock();
                let now = crate::platform::clock_ms();
                if st.owners.expire(now) {
                    owners_changed(&core, &mut st);
                }
                // Asleep, this wait stops counting; the 30 s cap checks again soon after waking.
                let next = st.owners.next_expiry().map(|at| Duration::from_millis(at.saturating_sub(now)));
                next.map_or(Duration::from_secs(30), |next| next.min(Duration::from_secs(30)))
            };
            tokio::select! {
                _ = core.layout_due.notified() => tokio::time::sleep(Duration::from_millis(100)).await,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    });
}

/// Layout subscribers hear when the terminals no pane shows change, though
/// the layout itself (and its version) did not.
fn unplaced_changed(core: &Core) {
    let mut st = core.lock();
    let now: Vec<Identity> = unplaced(core, &st).into_iter().map(|u| u.identity).collect();
    if now != st.layout_unplaced {
        st.layout_unplaced = now;
        let version = st.layout.version;
        core.layout_event(&mut st, version);
    }
}

/// What the app labels the terminals it starts with (`nearshell.owner`).
const APP_LABEL: (&str, &str) = ("nearshell.owner", "nearshell");

fn reconcile(core: &Core) {
    use crate::layout::reconcile::{Seen, World};
    let mut st = core.lock();
    let st = &mut *st;
    // While the layout follows the app's document, the app reconciles it.
    if !st.layout.owned {
        return;
    }
    let seen: Vec<Seen> = st
        .reg
        .terminals
        .values()
        .map(|t| Seen {
            identity: Identity { core_id: core.info.id.clone(), address: t.address.clone(), created_ms: t.created_ms },
            live: t.is_live(),
            parent: t.parent.clone().filter(|p| !p.contains('/')),
            // Where its program works now, else last did, else started.
            cwd: [t.foreground.as_ref().map(|f| &f.cwd), t.last_cwd.as_ref(), Some(&t.cwd)]
                .into_iter()
                .flatten()
                .find(|c| crate::platform::is_absolute_folder(c))
                .map(|c| crate::platform::long_path(c)),
            pane: t.labels.contains_key(PANE_LABEL),
            app: t.labels.contains_key(PANE_LABEL) || t.labels.get(APP_LABEL.0).is_some_and(|v| v == APP_LABEL.1),
        })
        .collect();
    let home = crate::platform::long_path(&crate::platform::home());
    let world = World { here: &core.info.id, home: &home, terminals: seen };
    let mut doc = st.layout.doc.clone();
    if !crate::layout::reconcile::reconcile(&mut doc, &st.layout.closing, &world, &mut new_uuid) {
        return;
    }
    drop(world);
    if doc.validate().is_err() || Layout::fits(&doc).is_err() {
        let _ = writeln!(io::stderr(), "core: layout reconciliation would break the layout; skipped");
        return;
    }
    let next = Layout { doc, ..st.layout.clone() };
    if save(core, st, next).is_err() {
        let _ = writeln!(io::stderr(), "core: cannot save the layout");
    }
}

/// A random (version 4) UUID, upper case.
pub(crate) fn new_uuid() -> String {
    let mut hex: Vec<char> = crate::platform::random_hex().to_uppercase().chars().collect();
    hex[12] = '4';
    hex[16] = ['8', '9', 'A', 'B'][hex[16].to_digit(16).unwrap_or(0) as usize % 4];
    let hex: String = hex.into_iter().collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// One pass over the closing terminals: each ends and goes, or waits for a
/// later pass. One whose address now names another terminal (or nothing),
/// or that is on another core, is done. Returns the ones it took.
async fn finish_closes(core: Ctx<'_>) -> Vec<Identity> {
    let closing = core.lock().layout.closing.clone();
    for identity in &closing {
        if identity.core_id != core.info.id || end(core, &identity.address, identity.created_ms).await {
            done_closing(core, identity);
        }
    }
    closing
}

/// Ends and removes the terminal at `address` if it is the one created at
/// `created_ms`. Whether it is gone (or another).
async fn end(core: Ctx<'_>, address: &str, created_ms: u64) -> bool {
    let params = json!({"terminal": address});
    let record = match terminal(core, "terminal.get", params.clone()).await {
        Ok(record) => record,
        Err(e) => return e.kind == "not_found",
    };
    if record["created_ms"].as_u64() != Some(created_ms) {
        return true;
    }
    if record["state"] == "live" {
        match terminal(core, "terminal.kill", params.clone()).await {
            Ok(r) if r["state"] == "finished" => {}
            Ok(_) => return false,
            Err(e) => return e.kind == "not_found",
        }
    }
    match terminal(core, "terminal.rm", params).await {
        Ok(_) => true,
        Err(e) => e.kind == "not_found",
    }
}

/// A call on a terminal here.
async fn terminal(core: Ctx<'_>, method: &str, params: serde_json::Value) -> Result<serde_json::Value, RpcError> {
    let p: TerminalParams = serde_json::from_value(params).map_err(|e| RpcError::invalid_params(e.to_string()))?;
    let value = match method {
        "terminal.get" => serde_json::to_value(super::terminal_get(core, p).await?),
        "terminal.kill" => serde_json::to_value(super::terminal_kill(core, p).await?),
        _ => serde_json::to_value(super::terminal_rm(core, p).await?),
    };
    Ok(value.expect("result serializes"))
}

fn done_closing(core: &Core, identity: &Identity) {
    let mut st = core.lock();
    if !st.layout.closing.contains(identity) {
        return;
    }
    let mut next = st.layout.clone();
    next.closing.retain(|i| i != identity);
    // Not shown in the layout: no new version.
    if write(core, &mut st, next).is_err() {
        let _ = writeln!(io::stderr(), "core: cannot save the layout");
    }
}

/// Owners changed: a new version tells clients, and each terminal takes
/// the size of a viewer that may now type into it.
pub(crate) fn owners_changed(core: &Core, st: &mut State) {
    if save_owned(core, st, st.layout.clone(), true).is_err() {
        let _ = writeln!(io::stderr(), "core: cannot save the layout");
        // Owners are not saved anyway: clients still hear of the change, or
        // one that may no longer type would go on typing into nothing. The
        // saved version stays behind until a later save writes a newer one.
        if let Some(version) = st.layout.version.checked_add(1) {
            st.layout.version = version;
            core.layout_event(st, version);
        }
        resize_for_owners(core, st);
    }
}

/// Whether `device` (None: this machine's user) may type into the terminal
/// at `address` on `core_id`: a terminal no Space shows is anyone's.
fn may_type(st: &State, device: Option<&str>, core_id: &str, address: &str) -> bool {
    if device.is_none() && st.owners.is_empty() {
        return true;
    }
    st.layout.doc.space_of(core_id, address).is_none_or(|space| st.owners.owner(space) == device)
}

/// `may_type` for a terminal here.
pub(crate) fn may_type_here(core: &Core, st: &State, device: Option<&str>, id: u32) -> bool {
    if device.is_none() && st.owners.is_empty() {
        return true;
    }
    st.reg.terminals.get(&id).is_none_or(|t| may_type(st, device, &core.info.id, &t.address))
}

fn not_owner() -> RpcError {
    RpcError::new("not_owner", "another device has this terminal's Space", "take the Space over first")
}

/// Typing calls from a device need its Space (a call from this machine's
/// own user or its programs always goes through).
pub(super) fn check_typing(call: Ctx<'_>, id: u32) -> Result<(), RpcError> {
    let Some(d) = call.declared() else { return Ok(()) };
    if may_type_here(call, &call.lock(), Some(&d.device), id) { Ok(()) } else { Err(not_owner()) }
}

pub(super) async fn layout_takeover(call: Ctx<'_>, p: LayoutTakeoverParams) -> Result<LayoutResult, RpcError> {
    let mut space = p.space;
    crate::layout::model::fix_id(&mut space).map_err(|_| RpcError::invalid_params("space is a UUID"))?;
    let device = call.declared().map(|d| d.device.clone());
    let mut st = call.lock();
    if !st.layout.doc.spaces.iter().any(|s| s.id == space) {
        return Err(RpcError::new("not_found", "no such Space", "read layout.get"));
    }
    let now = crate::platform::clock_ms();
    // Taking over is something its user just did there.
    if let Some(seat) = call.declared().and_then(|d| d.seat) {
        st.owners.presence(seat, true, now);
    }
    if st.owners.take(&space, device.as_deref(), now) {
        owners_changed(call, &mut st);
    }
    Ok(result(call, &st))
}

pub(super) async fn layout_presence(call: Ctx<'_>, p: LayoutPresenceParams) -> Result<Empty, RpcError> {
    if let Some(seat) = call.declared().and_then(|d| d.seat) {
        // Right after its declaration (a plain connection's second request):
        // a connection that starts in the background never brought its device back.
        let first = call.plain.is_some_and(|p| p.replies.load(std::sync::atomic::Ordering::Relaxed) == 1);
        let now = crate::platform::clock_ms();
        match (p.foreground, first) {
            (false, true) => call.lock().owners.background_from_arrival(seat, now),
            (foreground, _) => call.lock().owners.presence(seat, foreground, now),
        }
        call.layout_due.notify_one();
    }
    Ok(Empty {})
}

pub(super) async fn layout_release(call: Ctx<'_>, p: LayoutReleaseParams) -> Result<LayoutResult, RpcError> {
    if call.declared().is_some() {
        return Err(RpcError::new("denied", "only this machine's own user releases a device", ""));
    }
    let mut st = call.lock();
    if st.owners.release(&p.device) {
        owners_changed(call, &mut st);
    }
    Ok(result(call, &st))
}
