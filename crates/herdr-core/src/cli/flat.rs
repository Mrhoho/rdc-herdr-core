//! Until the layout commands speak of the terminal list themselves: they are
//! written for Spaces of tabs, and this turns their layout calls into ones on
//! items and the answers back. Each item reads as a Space with one tab, both
//! by the item's id. Goes when the commands change.
use super::*;

type Send<'a> = &'a dyn Fn(&str, Value) -> Result<Value, RpcError>;

/// A layout call of these commands, sent through `send`.
pub(super) fn layout(method: &str, params: Value, send: Send) -> Result<Value, RpcError> {
    let params = match method {
        "layout.get" => json!({"items": true}),
        "layout.takeover" => json!({"item": params["space"]}),
        "layout.close" => {
            let named = |key: &str| params[key].as_array().cloned().unwrap_or_default();
            let items = [named("tabs"), named("spaces")].concat();
            json!({"panes": named("panes"), "items": items,
                "terminals": named("terminals"), "expected": named("expected")})
        }
        "layout.create" => {
            // The one that may come without `layout.get` before it.
            layout("layout.get", json!({}), send)?;
            json!({"edit": edit(&params["edit"]), "run": params["run"]})
        }
        "layout.apply" => {
            json!({"edits": params["edits"].as_array().into_iter().flatten().map(edit).collect::<Vec<_>>()})
        }
        _ => params,
    };
    let reply = send(method, params)?;
    if reply.get("spaces").is_some() {
        return Err(RpcError::new(
            "core_outdated",
            "the core there still keeps Spaces and tabs; this command needs a newer one",
            "update Nearshell on that machine",
        ));
    }
    Ok(if reply.get("items").is_some() { as_spaces(reply) } else { reply })
}

fn edit(e: &Value) -> Value {
    let (name, op) = e["operation"].as_object().and_then(|o| o.iter().next()).expect("one operation");
    let mut out = e.clone();
    out["operation"] = match name.as_str() {
        "newSpace" => json!({"newItem": {"item": op["tab"], "name": op["name"], "pane": op["pane"]}}),
        // One made in a Space goes right after it.
        "newTab" => {
            out["insertAfter"] = op["space"].clone();
            json!({"newItem": {"item": op["tab"], "name": op["name"], "pane": op["pane"]}})
        }
        "renameSpace" => json!({"renameItem": {"item": op["space"], "name": op["name"]}}),
        "renameTab" => json!({"renameItem": {"item": op["tab"], "name": op["name"]}}),
        "reorderSpace" => {
            out["expected"] = json!([]);
            json!({"reorderItem": {"item": op["space"], "before": op["before"], "order": op["order"]}})
        }
        _ => {
            let mut op = op.clone();
            if let Some(tab) = op.as_object_mut().and_then(|o| o.remove("tab")) {
                op["item"] = tab;
            }
            json!({name: op})
        }
    };
    out
}

fn as_spaces(mut l: Value) -> Value {
    let o = l.as_object_mut().expect("a layout");
    let items = o.remove("items").unwrap_or_default();
    let spaces = items.as_array().into_iter().flatten().map(|item| {
        let mut tab = item.clone();
        let mut space = json!({"id": item["id"], "name": item["name"]});
        for key in ["automaticName", "colorIndex", "wasSpace"] {
            if let Some(v) = tab.as_object_mut().and_then(|t| t.remove(key)) {
                space[key] = v;
            }
        }
        space["tabs"] = json!([tab]);
        space
    });
    let spaces: Vec<Value> = spaces.collect();
    o.insert("spaces".into(), spaces.into());
    if let Some(background) = o.remove("background") {
        o.insert("unplaced".into(), background);
    }
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_core_that_still_has_spaces_is_told_apart_and_nothing_starts_there() {
        let sent = std::cell::RefCell::new(vec![]);
        let old = |method: &str, _: Value| {
            sent.borrow_mut().push(method.to_string());
            Ok(json!({"version": 1, "spaces": [], "unplaced": [], "owners": {}}))
        };
        assert_eq!(layout("layout.get", json!({}), &old).unwrap_err().kind, "core_outdated");
        let new = json!({"edit": {"operation": {"newSpace": {"space": "s", "name": "", "tab": "t", "tabName": "", "pane": "p"}}}, "run": {}});
        assert_eq!(layout("layout.create", new, &old).unwrap_err().kind, "core_outdated");
        assert_eq!(*sent.borrow(), ["layout.get", "layout.get"]);
    }
}
