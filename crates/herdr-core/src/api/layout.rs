use super::*;
use crate::layout::edit::{Conflict, Edit, Operation};
use crate::layout::load::{self, FILE, Live, Loaded};
use crate::layout::model::{Background, Document, Error, Identity};
use crate::layout::owners::Owners;
use crate::layout::store::Layout;
use crate::paths::write_atomic;
use crate::runtime::State;
use std::collections::HashSet;
use std::path::Path;

const EDITS_MAX: usize = 64;
/// How often a layout file that could not be read is read again.
const READ_AGAIN: Duration = Duration::from_secs(2);

/// The layout at startup.
pub(crate) fn load(
    state: &Path,
    core_id: &str,
    docs: &BTreeMap<String, DocGetResult>,
    reg: &crate::terminals::Registry,
) -> Loaded {
    let app = docs.get(APP_DOCUMENT).cloned().unwrap_or_default();
    load::load(state, core_id, (&app.value, app.version), &live(core_id, reg))
}

/// The layout document of apps that kept it themselves.
const APP_DOCUMENT: &str = "nearshell.layout";

/// The live terminals, oldest first.
fn live(core_id: &str, reg: &crate::terminals::Registry) -> Vec<Live> {
    let live = reg.terminals.values().filter(|t| t.is_live()).map(|t| Live {
        identity: identity(core_id, t),
        pane: t.labels.get(PANE_LABEL).cloned(),
        listed: for_layout(t),
        helper: t.parent.is_some() && !t.labels.contains_key(PANE_LABEL),
    });
    let mut live: Vec<Live> = live.collect();
    live.sort_by_key(|t| t.identity.created_ms);
    live
}

/// Reads a layout file that could not be read before, and takes it: its
/// items, and for each the owner its terminals had until now (if they had
/// one and the same).
fn read_again(core: &Core) {
    let mut st = core.lock();
    let st = &mut *st;
    if !st.layout_unread {
        return;
    }
    let app = st.docs.get(APP_DOCUMENT).cloned().unwrap_or_default();
    let live = live(&core.info.id, &st.reg);
    let Ok(mut next) = load::attempt(&core.paths.state, &core.info.id, (&app.value, app.version), &live) else {
        return;
    };
    let _ = writeln!(io::stderr(), "core: layout_read_again items={}", next.doc.items.len());
    let from = |item: &crate::layout::model::Item| {
        let before = item.root.identities().into_iter().filter_map(|t| st.layout.doc.item_of(&t.core_id, &t.address));
        let before: Vec<&str> = before.collect();
        let same = before.windows(2).all(|w| st.owners.owner(w[0]) == st.owners.owner(w[1]));
        before.first().filter(|_| same).map(|id| id.to_string())
    };
    let owners = next.doc.items.iter().map(|i| (i.id.clone(), from(i))).collect();
    st.owners.carry_over(owners);
    st.layout_unread = false;
    next.version = next.version.max(st.layout.version);
    st.layout = next;
    owners_changed(core, st);
}

/// Changes to the list wait until its file was read: made to the stand-in,
/// they would be lost when it is.
fn check_read(st: &State) -> Result<(), RpcError> {
    if !st.layout_unread {
        return Ok(());
    }
    Err(RpcError::new(
        "layout_unavailable",
        "the list of terminals cannot be read from disk right now; nothing was changed",
        "programs run on; the core reads it again every few seconds: retry",
    ))
}

fn identity(core_id: &str, t: &Terminal) -> Identity {
    Identity { core_id: core_id.into(), address: t.address.clone(), created_ms: t.created_ms }
}

/// Whether the app started `t`, or it was started for a pane.
fn for_layout(t: &Terminal) -> bool {
    t.labels.contains_key(PANE_LABEL) || t.labels.get(APP_LABEL.0).is_some_and(|v| v == APP_LABEL.1)
}

/// What only clients of a core with Spaces send. They cannot read this
/// layout: one stable error tells them so, whatever they ask of it.
pub(crate) fn check_client(method: &str, params: &serde_json::Value) -> Result<(), RpcError> {
    let old_edit = |e: &serde_json::Value| {
        const GONE: [&str; 5] = ["newSpace", "newTab", "renameTab", "reorderSpace", "renameSpace"];
        e.get("insertAfterTab").is_some()
            || e.get("automaticSpaceName").is_some()
            || e["operation"]
                .as_object()
                .is_some_and(|o| o.iter().any(|(name, op)| GONE.contains(&name.as_str()) || op.get("tab").is_some()))
    };
    let old = match method {
        "layout.get" => params["items"] != true,
        "layout.own" => true,
        "layout.takeover" => params.get("space").is_some(),
        "layout.close" => params.get("tabs").is_some() || params.get("spaces").is_some(),
        "layout.create" => old_edit(&params["edit"]),
        "layout.apply" => params["edits"].as_array().is_some_and(|edits| edits.iter().any(old_edit)),
        _ => false,
    };
    if !old {
        return Ok(());
    }
    Err(RpcError::new(
        "client_outdated",
        "this core keeps a list of terminals, not Spaces and tabs; the client is too old for it",
        "update the app (or nhc) this came from",
    ))
}

/// Writes `next` as a new version of the layout, or leaves everything as it was.
fn save(core: &Core, st: &mut State, next: Layout) -> Result<(), RpcError> {
    save_owned(core, st, next, false)
}

/// As `save`; `owners_moved`: who owns what changed too.
fn save_owned(core: &Core, st: &mut State, mut next: Layout, owners_moved: bool) -> Result<(), RpcError> {
    next.version = st.layout.version.checked_add(1).ok_or_else(|| RpcError::internal("layout version exhausted"))?;
    write(core, st, next)?;
    // Items that are gone are no one's.
    let State { owners, layout, .. } = st;
    let dropped = owners.keep(|id| layout.doc.item(id).is_some());
    let version = st.layout.version;
    core.layout_event(st, version);
    // A terminal may now be in another item, and so another's to size.
    if owners_moved || dropped || ownership_in_play(st) {
        resize_for_owners(core, st);
    }
    Ok(())
}

/// Whether anyone's typing is checked now: a device owns an item, or a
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
    if st.layout_unread {
        st.layout = next;
        return Ok(());
    }
    let bytes = serde_json::to_vec(&next).expect("layout serializes");
    write_atomic(&core.paths.state.join(FILE), &bytes)
        .map_err(|e| RpcError::internal(format!("cannot save the layout: {}", e.kind())))?;
    st.layout = next;
    Ok(())
}

/// Live terminals here that no pane shows and none is closing.
pub(crate) fn background(core: &Core, st: &State) -> Vec<Background> {
    let taken: HashSet<&Identity> = st.layout.doc.identities().into_iter().chain(&st.layout.closing).collect();
    let here = st.reg.terminals.values().filter(|t| t.is_live()).map(|t| identity(&core.info.id, t));
    here.filter(|i| !taken.contains(i)).map(|identity| Background { identity, effect: None }).collect()
}

fn result(core: &Core, st: &State) -> LayoutResult {
    LayoutResult {
        version: st.layout.version,
        items: st.layout.doc.items.clone(),
        background: background(core, st).into_iter().map(|u| u.identity).collect(),
        owners: st.owners.list(),
        caller: None,
    }
}

pub(super) async fn layout_get(core: Ctx<'_>, _: LayoutGetParams) -> Result<LayoutResult, RpcError> {
    let caller = core.declared().map(|d| d.device.clone());
    let st = core.lock();
    Ok(LayoutResult { caller, ..result(core, &st) })
}

pub(super) async fn layout_apply(core: Ctx<'_>, p: LayoutApplyParams) -> Result<LayoutResult, RpcError> {
    if p.edits.is_empty() || p.edits.len() > EDITS_MAX {
        return Err(RpcError::invalid_params(format!("give 1 to {EDITS_MAX} edits")));
    }
    let mut st = core.lock();
    check_read(&st)?;
    let mut doc = st.layout.doc.clone();
    let mut pool = background(core, &st);
    let mut owners = st.owners.clone();
    let mut changed = false;
    for (i, mut edit) in p.edits.into_iter().enumerate() {
        edit.fix_ids().map_err(|_| RpcError::invalid_params(format!("edit {i}: ids are UUIDs")))?;
        if edit.done(&doc) {
            continue;
        }
        match edit.apply(&mut doc, &mut pool) {
            Ok(Ok(())) => {
                settle_owners(core, &mut owners, &edit)?;
                changed = true;
            }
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
        let next = Layout { doc, ..st.layout.clone() };
        save_with(core, &mut st, next, owners)?;
    }
    Ok(result(core, &st))
}

/// Who owns what `edit` made: the device that made the item (else this
/// machine's user), or the owner of the item a pane was taken out of.
/// A pane never changes hands by moving.
fn settle_owners(call: Ctx<'_>, owners: &mut Owners, edit: &Edit) -> Result<(), RpcError> {
    match &edit.operation {
        // Also where its id was another item's until an edit before this one.
        Operation::NewItem { item, .. } => {
            let device = call.declared().map(|d| d.device.as_str());
            owners.take(item, device, crate::platform::clock_ms());
        }
        Operation::Detach { source, item, .. } => owners.inherit(source, item),
        Operation::Move { source, destination, .. } if owners.owner(source) != owners.owner(destination) => {
            return Err(not_owner());
        }
        _ => {}
    }
    Ok(())
}

/// Saves `next` with `owners`, or leaves both as they were.
fn save_with(core: &Core, st: &mut State, next: Layout, owners: Owners) -> Result<(), RpcError> {
    let before = std::mem::replace(&mut st.owners, owners);
    let saved = save(core, st, next);
    if saved.is_err() {
        st.owners = before;
    }
    saved
}

fn refusal(i: usize, e: Error) -> RpcError {
    match e {
        Error::Invalid => RpcError::invalid_params(format!("edit {i} breaks the layout's rules")),
        Error::Capacity => RpcError::new("capacity", format!("edit {i} makes the layout too big"), "close panes first"),
    }
}

/// The label that ties a terminal to the pane it was started for.
pub(crate) const PANE_LABEL: &str = "nearshell.pane";

pub(super) async fn layout_create(core: Ctx<'_>, p: LayoutCreateParams) -> Result<LayoutResult, RpcError> {
    let LayoutCreateParams { mut edit, mut run } = p;
    edit.fix_ids().map_err(|_| RpcError::invalid_params("ids are UUIDs"))?;
    let Some((pane, _)) = edit.created() else {
        return Err(RpcError::invalid_params("create takes a newItem or split edit"));
    };
    let pane = pane.to_string();
    here(core, run.on.as_deref())?;
    let target = core.info.id.clone();
    let found = {
        let mut st = core.lock();
        check_read(&st)?;
        if shows(&st.layout.doc, &pane) {
            return Ok(result(core, &st));
        }
        // Where it goes must still be there before anything starts.
        let probe = Identity { core_id: target.clone(), address: "t1".into(), created_ms: u64::MAX };
        let mut trial = edit.clone();
        *trial.created().expect("a creation").1 = probe.clone();
        let mut doc = st.layout.doc.clone();
        match trial.apply(&mut doc, &mut vec![Background { identity: probe, effect: None }]) {
            Ok(Ok(())) => Layout::fits(&doc).map_err(|e| refusal(0, e))?,
            Ok(Err(Conflict)) => return Err(conflict("the edit does not match the layout now")),
            Err(e) => return Err(refusal(0, e)),
        }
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
            identity(&target, &t)
        }
    };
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
    let mut pool = background(core, &st);
    if !pool.iter().any(|u| u.identity == identity) {
        pool.push(Background { identity, effect: None });
    }
    match edit.apply(&mut doc, &mut pool) {
        Ok(Ok(())) => {
            Layout::fits(&doc).map_err(|e| refusal(0, e))?;
            let mut owners = st.owners.clone();
            settle_owners(core, &mut owners, &edit)?;
            let next = Layout { doc, ..st.layout.clone() };
            save_with(core, &mut st, next, owners)?;
            Ok(result(core, &st))
        }
        Ok(Err(Conflict)) => Err(conflict("the layout changed while the terminal started; it is in the background")),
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
            .with_hint(format!("for another machine's: {CLI_NAME} -m <machine> open"))),
    }
}

fn shows(doc: &Document, pane: &str) -> bool {
    doc.item_with(pane).is_some()
}

/// Whether a terminal started for `pane` on `target` (this core) is
/// closing: the pane was closed, though its terminal may not have ended yet
/// (or has, and is not yet removed).
fn closed(st: &State, target: &str, pane: &str) -> bool {
    st.reg
        .terminals
        .values()
        .filter(|t| t.labels.get(PANE_LABEL).is_some_and(|p| p == pane))
        .map(|t| identity(target, t))
        .any(|i| st.layout.closing.contains(&i))
}

/// The live terminal on `target` (this core) already started for `pane`, if any.
fn labelled(st: &State, target: &str, pane: &str) -> Result<Option<Identity>, RpcError> {
    let mut found: Vec<Identity> = st
        .reg
        .terminals
        .values()
        .filter(|t| t.is_live() && t.labels.get(PANE_LABEL).is_some_and(|p| p == pane))
        .map(|t| identity(target, t))
        .collect();
    match found.len() {
        0 | 1 => Ok(found.pop()),
        _ => Err(RpcError::internal("several terminals were started for this pane")),
    }
}

pub(super) async fn layout_close(core: Ctx<'_>, mut p: LayoutCloseParams) -> Result<LayoutResult, RpcError> {
    let mut ids = [p.panes, p.items].concat();
    if ids.len() + p.terminals.len() > 256 {
        return Err(RpcError::invalid_params("close at most 256 things at once"));
    }
    ids.iter_mut()
        .chain(p.expected.iter_mut().map(|e| &mut e.id))
        .try_for_each(|id| crate::layout::model::fix_id(id))
        .map_err(|_| RpcError::invalid_params("ids are UUIDs"))?;
    let mut st = core.lock();
    check_read(&st)?;
    // An item that changed since the caller looked is not closed blind; one
    // already gone is closed.
    if p.expected.iter().any(|e| st.layout.doc.item(&e.id).is_some_and(|i| i.generation != e.generation)) {
        return Err(conflict("an item changed since it was read"));
    }
    let mut gone = vec![];
    for item in &st.layout.doc.items {
        leaves(&item.root, ids.contains(&item.id), &ids, &mut gone);
    }
    // Terminals in the background: one a pane shows now is not closed from here; one
    // already gone is closed.
    if !p.terminals.is_empty() {
        let placed = st.layout.doc.identities();
        if p.terminals.iter().any(|t| placed.contains(&t)) {
            return Err(conflict("a terminal is shown in a pane now"));
        }
        let pool = background(core, &st);
        gone.extend(p.terminals.into_iter().filter(|t| pool.iter().any(|u| &u.identity == t)));
    }
    gone.retain(|i| !st.layout.closing.contains(i));
    if !gone.is_empty() {
        let mut next = st.layout.clone();
        next.doc.close(&gone.iter().collect()).map_err(|e| refusal(0, e))?;
        next.closing.extend(gone);
        save(core, &mut st, next)?;
        core.layout_due.notify_one();
    }
    Ok(result(core, &st))
}

/// The terminals of an item's panes named in `ids` (every one when `whole`).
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
            read_again(&core);
            follow_terminals(&core);
            background_changed(&core);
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
                let most = if st.layout_unread { READ_AGAIN } else { Duration::from_secs(30) };
                next.map_or(most, |next| next.min(most))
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
fn background_changed(core: &Core) {
    let mut st = core.lock();
    let now: Vec<Identity> = background(core, &st).into_iter().map(|u| u.identity).collect();
    if now != st.layout_background {
        st.layout_background = now;
        let version = st.layout.version;
        core.layout_event(&mut st, version);
    }
}

/// What the app labels the terminals it starts with (`nearshell.owner`).
const APP_LABEL: (&str, &str) = ("nearshell.owner", "nearshell");

fn follow_terminals(core: &Core) {
    use crate::layout::reconcile::{Seen, World, reconcile, take_out_ended};
    let mut st = core.lock();
    let st = &mut *st;
    let seen: Vec<Seen> = st
        .reg
        .terminals
        .values()
        .map(|t| Seen {
            identity: identity(&core.info.id, t),
            live: t.is_live(),
            parent: t.parent.clone().filter(|p| !p.contains('/')),
            // Where its program works now, else last did, else started.
            cwd: [t.foreground.as_ref().map(|f| &f.cwd), t.last_cwd.as_ref(), Some(&t.cwd)]
                .into_iter()
                .flatten()
                .find(|c| crate::platform::is_absolute_folder(c))
                .map(|c| crate::platform::long_path(c)),
            pane: t.labels.contains_key(PANE_LABEL),
            app: for_layout(t),
        })
        .collect();
    let home = crate::platform::long_path(&crate::platform::home());
    let world = World { here: &core.info.id, home: &home, terminals: seen };
    let mut doc = st.layout.doc.clone();
    if !reconcile(&mut doc, &st.layout.closing, &world, &mut new_uuid) {
        return;
    }
    if doc.validate().is_err() || Layout::fits(&doc).is_err() {
        // No room for a helper or a name: ended terminals go all the same.
        doc = st.layout.doc.clone();
        if !take_out_ended(&mut doc, &world) {
            return;
        }
    }
    drop(world);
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
/// at `address` on `core_id`: a terminal in the background is anyone's.
fn may_type(st: &State, device: Option<&str>, core_id: &str, address: &str) -> bool {
    if device.is_none() && st.owners.is_empty() {
        return true;
    }
    st.layout.doc.item_of(core_id, address).is_none_or(|item| st.owners.owner(item) == device)
}

/// `may_type` for a terminal here.
pub(crate) fn may_type_here(core: &Core, st: &State, device: Option<&str>, id: u32) -> bool {
    if device.is_none() && st.owners.is_empty() {
        return true;
    }
    st.reg.terminals.get(&id).is_none_or(|t| may_type(st, device, &core.info.id, &t.address))
}

fn not_owner() -> RpcError {
    RpcError::new("not_owner", "another device has this terminal", "take it over first")
}

/// Typing calls from a device need its item (a call from this machine's
/// own user or its programs always goes through).
pub(super) fn check_typing(call: Ctx<'_>, id: u32) -> Result<(), RpcError> {
    let Some(d) = call.declared() else { return Ok(()) };
    if may_type_here(call, &call.lock(), Some(&d.device), id) { Ok(()) } else { Err(not_owner()) }
}

pub(super) async fn layout_takeover(call: Ctx<'_>, p: LayoutTakeoverParams) -> Result<LayoutResult, RpcError> {
    let mut item = p.item;
    crate::layout::model::fix_id(&mut item).map_err(|_| RpcError::invalid_params("item is a UUID"))?;
    let device = call.declared().map(|d| d.device.clone());
    let mut st = call.lock();
    if st.layout.doc.item(&item).is_none() {
        return Err(RpcError::new("not_found", "no such terminal in the list", "read layout.get"));
    }
    let now = crate::platform::clock_ms();
    // Taking over is something its user just did there.
    if let Some(seat) = call.declared().and_then(|d| d.seat) {
        st.owners.presence(seat, true, now);
    }
    if st.owners.take(&item, device.as_deref(), now) {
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
