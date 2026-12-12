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
    let app = docs.get(APP_DOCUMENT).cloned().unwrap_or_default();
    match layout.follow(core_id, &app.value, app.version) {
        Ok(false) => {}
        Ok(true) => {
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

/// Writes `next` and makes it the layout, or leaves everything as it was.
fn save(core: &Core, st: &mut State, mut next: Layout) -> Result<(), RpcError> {
    next.version = st.layout.version.checked_add(1).ok_or_else(|| RpcError::internal("layout version exhausted"))?;
    let bytes = serde_json::to_vec(&next).expect("layout serializes");
    write_atomic(&core.paths.state.join(FILE), &bytes)
        .map_err(|e| RpcError::internal(format!("cannot save the layout: {}", e.kind())))?;
    st.layout = next;
    let version = st.layout.version;
    core.layout_event(st, version);
    Ok(())
}

/// Live terminals here and on connected machines that no pane shows and
/// none is closing.
pub(crate) fn unplaced(core: &Core, st: &State) -> Vec<Unplaced> {
    let taken: HashSet<&Identity> = st.layout.doc.identities().into_iter().chain(&st.layout.closing).collect();
    let here = st.reg.terminals.values().filter(|t| t.is_live()).map(|t| Identity {
        core_id: core.info.id.clone(),
        address: t.address.clone(),
        created_ms: t.created_ms,
    });
    let afar = st.mirrors.iter().flat_map(|(machine, terminals)| {
        terminals.values().filter(|t| t["state"] == "live").filter_map(|t| {
            Some(Identity {
                core_id: machine.clone(),
                address: t["address"].as_str()?.rsplit('/').next()?.to_string(),
                created_ms: t["created_ms"].as_u64()?,
            })
        })
    });
    here.chain(afar).filter(|i| !taken.contains(i)).map(|identity| Unplaced { identity, effect: None }).collect()
}

fn result(core: &Core, st: &State) -> LayoutResult {
    LayoutResult {
        version: st.layout.version,
        spaces: st.layout.doc.spaces.clone(),
        unplaced: unplaced(core, st).into_iter().map(|u| u.identity).collect(),
    }
}

pub(super) async fn layout_get(core: Ctx<'_>, _: Empty) -> Result<LayoutResult, RpcError> {
    let st = core.lock();
    Ok(result(core, &st))
}

pub(super) async fn layout_apply(core: Ctx<'_>, p: LayoutApplyParams) -> Result<LayoutResult, RpcError> {
    if p.edits.is_empty() || p.edits.len() > EDITS_MAX {
        return Err(RpcError::invalid_params(format!("give 1 to {EDITS_MAX} edits")));
    }
    let mut st = core.lock();
    let mut doc = st.layout.doc.clone();
    let mut pool = unplaced(core, &st);
    let mut changed = false;
    for (i, mut edit) in p.edits.into_iter().enumerate() {
        edit.fix_ids().map_err(|_| RpcError::invalid_params(format!("edit {i}: ids are UUIDs")))?;
        if done(&doc, &edit) {
            continue;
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
        save(core, &mut st, next)?;
    }
    Ok(result(core, &st))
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
