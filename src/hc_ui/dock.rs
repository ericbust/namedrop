//! Personal-layout docking through the running app's control socket.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
mod layout;

const OWNER: &str = "namedrop-dock-v1";
const ID: &str = "namedrop-owned-dock";
const ROOT_KEYS: &[&str] = &[
    "options",
    "cloned_from",
    "titlebar",
    "traffic_lights",
    "preview",
    "terminal_menu",
    "link_handlers",
    "toast",
    "window_blur",
];

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct DockState {
    #[serde(default)]
    undocked: bool,
    #[serde(default)]
    layouts: BTreeMap<String, SavedDock>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedDock {
    before: String,
    after: String,
    mode: u32,
    cloned_from: Option<String>,
    wrapper: Option<String>,
}
fn state_path(app: &Path) -> PathBuf {
    app.join(".namedrop-dock.json")
}
fn dock_state(app: &Path) -> Result<DockState, String> {
    serde_json::from_value(super::install::read_json(&state_path(app))?).map_err(|e| e.to_string())
}
fn save_state(app: &Path, state: &DockState) -> Result<(), String> {
    crate::installed_runtime::retirement::atomic_json(
        &state_path(app),
        &serde_json::to_value(state).map_err(|e| e.to_string())?,
    )
}
#[derive(Clone, Copy, Debug)]
pub enum DockRequest {
    Dock { clone_shipped: bool },
    Undock,
}

pub fn app_call(app: &Path, request: Value) -> Result<Value, String> {
    let mut socket = UnixStream::connect(app.join("herdr-app.sock"))
        .map_err(|e| format!("Open the Herdr app window first: {e}"))?;
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| format!("Socket timeout: {e}"))?;
    socket
        .set_write_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| format!("Socket timeout: {e}"))?;
    writeln!(socket, "{request}").map_err(|e| format!("Socket write: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut bytes = Vec::new();
    loop {
        if Instant::now() >= deadline {
            return Err("Herdr app response timed out".into());
        }
        let mut chunk = [0; 4096];
        let count = socket
            .read(&mut chunk)
            .map_err(|e| format!("Socket read: {e}"))?;
        if count == 0 {
            return Err("Herdr app closed the socket before replying".into());
        }
        let newline = chunk[..count].iter().position(|byte| *byte == b'\n');
        bytes.extend_from_slice(&chunk[..newline.unwrap_or(count)]);
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("Herdr app response is too large".into());
        }
        if newline.is_some() {
            break;
        }
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if let Some(error) = value.get("error") {
        return Err(error.to_string());
    }
    Ok(value)
}
fn layout_path(app: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err("Invalid Herdr app layout name".into());
    }
    Ok(app.join("layouts").join(format!("{name}.json")))
}
pub fn contains_namedrop(tree: &Value) -> bool {
    tree["content"]["mod"] == "namedrop"
        || tree["children"]
            .as_array()
            .is_some_and(|children| children.iter().any(contains_namedrop))
        || tree["floating"]
            .as_array()
            .is_some_and(|floats| floats.iter().any(contains_namedrop))
}

pub fn shown_namedrop(app: &Path, name: &str, tree: &Value) -> Result<bool, String> {
    layout_path(app, name)?;
    // Like the app, unreadable saved clicks have no effect.
    let state = fs::read(app.join("layouts/.state").join(format!("{name}.json")))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    fn find<'a>(tree: &'a Value, id: &Value, field: &str) -> Option<&'a Value> {
        if field == "nodes" && tree["id"] == *id {
            return Some(tree);
        }
        if field == "floats"
            && let Some(found) = tree["floating"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["id"] == *id))
        {
            return Some(found);
        }
        tree["children"]
            .as_array()
            .and_then(|items| items.iter().find_map(|item| find(item, id, field)))
    }
    fn click<'a>(state: &'a Value, node: &Value, field: &str, key: &str) -> Option<&'a Value> {
        let id = node["id"].as_str()?;
        let value = state[field][id].get(key)?;
        if state["file"].is_object() {
            let old = find(&state["file"], &node["id"], field)?;
            let equal = if key == "hidden" {
                old[key].as_bool().unwrap_or(false) == node[key].as_bool().unwrap_or(false)
            } else {
                old[key] == node[key]
            };
            if !equal {
                return None;
            }
        }
        Some(value)
    }
    fn visible(node: &Value, state: &Value) -> bool {
        if click(state, node, "nodes", "hidden")
            .unwrap_or(&node["hidden"])
            .as_bool()
            .unwrap_or(false)
        {
            return false;
        }
        if node["content"]["mod"] == "namedrop" {
            return true;
        }
        if node["floating"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                !click(state, item, "floats", "hidden")
                    .unwrap_or(&item["hidden"])
                    .as_bool()
                    .unwrap_or(false)
                    && item["content"]["mod"] == "namedrop"
            })
        }) {
            return true;
        }
        let Some(children) = node["children"].as_array() else {
            return false;
        };
        if node["type"] == "stack" {
            let active = click(state, node, "nodes", "active")
                .filter(|active| children.iter().any(|child| child["id"] == **active))
                .unwrap_or(&node["active"]);
            let mut visible_children = children.iter().filter(|child| {
                !click(state, child, "nodes", "hidden")
                    .unwrap_or(&child["hidden"])
                    .as_bool()
                    .unwrap_or(false)
            });
            return visible_children
                .clone()
                .find(|child| child["id"] == *active)
                .or_else(|| visible_children.next())
                .is_some_and(|child| visible(child, state));
        }
        children.iter().any(|child| visible(child, state))
    }
    Ok(visible(tree, &state))
}
fn owned(tree: &Value) -> bool {
    tree["type"] == "block"
        && tree["id"] == ID
        && tree["content"]["mod"] == "namedrop"
        && tree["content"]["props"]["namedropOwner"] == OWNER
}
fn remove_owned(tree: &mut Value) -> bool {
    let mut changed = false;
    for key in ["children", "floating"] {
        if let Some(children) = tree.get_mut(key).and_then(Value::as_array_mut) {
            children.retain(|child| {
                let keep = !owned(child);
                changed |= !keep;
                keep
            });
            for child in children {
                changed |= remove_owned(child);
            }
        }
    }
    changed
}
pub fn current_layout(app: &Path, status: &Value) -> Result<(String, Value), String> {
    let name = status["layout"]
        .as_str()
        .ok_or("Herdr app did not report its current layout")?;
    let rejected_prefix = format!("layouts/{name}.json was not applied:");
    if status["errors"].as_array().is_some_and(|errors| {
        errors.iter().any(|error| {
            error
                .as_str()
                .is_some_and(|message| message.starts_with(&rejected_prefix))
        })
    }) {
        return Err(format!(
            "The current Herdr app layout was not applied. Fix layouts/{name}.json before docking."
        ));
    }
    let tree = fs::read(layout_path(app, name)?).map_err(|e| e.to_string())?;
    Ok((
        name.into(),
        serde_json::from_slice(&tree).map_err(|e| e.to_string())?,
    ))
}
fn has_owned(tree: &Value) -> bool {
    owned(tree)
        || ["children", "floating"].iter().any(|key| {
            tree[*key]
                .as_array()
                .is_some_and(|items| items.iter().any(has_owned))
        })
}

fn undock_layout(app: &Path, name: &str, state: &mut DockState) -> Result<bool, String> {
    let path = layout_path(app, name)?;
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut tree: Value = match serde_json::from_str(&text) {
        Ok(tree) => tree,
        Err(error) if state.layouts.contains_key(name) || text.contains(OWNER) => {
            return Err(format!("{} can't be read: {error}", path.display()));
        }
        Err(_) => return Ok(false),
    };
    let saved = state.layouts.get(name);
    if let Some(saved) = saved
        && text == saved.after
    {
        layout::write(&path, &saved.before)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(saved.mode))
            .map_err(|e| e.to_string())?;
    } else {
        let changed = if owned(&tree) {
            tree = json!({"id":"namedrop-empty-root","type":"row","children":[]});
            true
        } else {
            remove_owned(&mut tree)
        };
        if !changed {
            return Ok(false);
        }
        let mut unwrapped = None;
        if let Some(saved) = saved
            && saved.wrapper.is_some()
            && saved.wrapper.as_deref() == tree["id"].as_str()
            && tree["children"]
                .as_array()
                .is_some_and(|items| items.len() == 1)
            && serde_json::from_str::<Value>(&saved.after).is_ok_and(|after| {
                let wrapper_fields = |node: &Value| {
                    node.as_object()
                        .unwrap()
                        .iter()
                        .filter(|(key, _)| {
                            key.as_str() != "children" && !ROOT_KEYS.contains(&key.as_str())
                        })
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect::<BTreeMap<_, _>>()
                };
                wrapper_fields(&tree) == wrapper_fields(&after)
            })
        {
            let mut child = tree["children"][0].take();
            for key in ROOT_KEYS {
                if let Some(value) = tree.get_mut(*key) {
                    child[*key] = value.take();
                }
            }
            tree = child;
            unwrapped = Some(layout::unwrap(&text, &tree, ROOT_KEYS)?);
        }
        let output = match unwrapped {
            Some(text) => text,
            None => layout::render(&text, &tree)?,
        };
        layout::write(&path, &output)?;
    }
    state.layouts.remove(name);
    save_state(app, state)?;
    Ok(true)
}

pub(super) fn undock_all(app: &Path) -> Result<(), String> {
    let mut state = dock_state(app)?;
    let entries = match fs::read_dir(app.join("layouts")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.path().extension().is_some_and(|ext| ext == "json") {
            let name = entry
                .path()
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or("Invalid layout filename")?
                .to_owned();
            undock_layout(app, &name, &mut state)?;
        }
    }
    Ok(())
}

pub fn apply(app: &Path, request: DockRequest) -> Result<Value, String> {
    let docking = matches!(request, DockRequest::Dock { .. });
    if docking && !app.join("mods/namedrop/mod.json").is_file() {
        return Err("Install Namedrop in this Herdr app home before docking. Run sh scripts/install.sh --host hc.".into());
    }
    let status = app_call(app, json!({"status":true}))?;
    let (mut name, mut tree) = current_layout(app, &status)?;
    let original = name.clone();
    let mut state = dock_state(app)?;
    if !docking {
        state.undocked = true;
        save_state(app, &state)?;
        let changed = undock_layout(app, &name, &mut state)?;
        let (_, tree) = current_layout(app, &status)?;
        return Ok(
            json!({"layout":name,"changed":changed,"docked":shown_namedrop(app,&name,&tree)?,"message":if changed {"Namedrop panel undocked."} else {"Nothing to undock"}}),
        );
    }
    if matches!(
        request,
        DockRequest::Dock {
            clone_shipped: false
        }
    ) && state.undocked
    {
        return Ok(
            json!({"layout":name,"changed":false,"docked":shown_namedrop(app,&name,&tree)?,"hint":"Automatic docking remains disabled by your choice. Run namedrop hc dock to enable it again."}),
        );
    }
    if matches!(
        request,
        DockRequest::Dock {
            clone_shipped: true
        }
    ) {
        state.undocked = false;
        save_state(app, &state)?;
    }
    if shown_namedrop(app, &name, &tree)? {
        return Ok(json!({"layout":name,"changed":false,"docked":true}));
    }
    if has_owned(&tree) || tree["hidden"] == true {
        return Ok(
            json!({"layout":name,"changed":false,"docked":false,"hint":"Show Namedrop's hidden panel or select its stack child in the Herdr app's View menu, then run namedrop hc dock again."}),
        );
    }
    if !matches!(
        tree["type"].as_str(),
        Some("row" | "column" | "stack" | "block")
    ) {
        return Err("Docking needs a supported layout tree".into());
    }
    fn collision(tree: &Value) -> bool {
        tree["id"] == ID
            || ["children", "floating"].iter().any(|key| {
                tree[*key]
                    .as_array()
                    .is_some_and(|children| children.iter().any(collision))
            })
    }
    if collision(&tree) {
        return Err("The layout already uses Namedrop's reserved dock ID".into());
    }
    let installed = super::install::read_json(&app.join("installed.json"))?;
    let shipped = installed.get(format!("layout:{name}")).is_some()
        || (!app.join("installed.json").exists()
            && matches!(name.as_str(), "main" | "terminals" | "win98"));
    if shipped {
        if matches!(
            request,
            DockRequest::Dock {
                clone_shipped: false
            }
        ) {
            return Ok(
                json!({"layout":name,"changed":false,"docked":false,"hint":"Open Namedrop from the command palette and click Dock on the right, or run namedrop hc dock."}),
            );
        }
        for (candidate, saved) in &state.layouts {
            if saved.cloned_from.as_deref() != Some(&original)
                || !layout_path(app, candidate)?.is_file()
            {
                continue;
            }
            let Ok((_, existing)) = current_layout(app, &json!({"layout":candidate})) else {
                continue;
            };
            if has_owned(&existing) && shown_namedrop(app, candidate, &existing)? {
                app_call(app, json!({"do":"layout.switch","args":{"name":candidate}}))?;
                return Ok(
                    json!({"layout":candidate,"changed":false,"docked":true,"cloned_from":original}),
                );
            }
        }
        for entry in fs::read_dir(app.join("layouts")).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(candidate) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok((_, existing)) = current_layout(app, &json!({"layout":candidate})) else {
                continue;
            };
            if existing["cloned_from"]["name"] == original
                && has_owned(&existing)
                && shown_namedrop(app, candidate, &existing)?
            {
                app_call(app, json!({"do":"layout.switch","args":{"name":candidate}}))?;
                return Ok(
                    json!({"layout":candidate,"changed":false,"docked":true,"cloned_from":original}),
                );
            }
        }
        let base = format!("{name}-namedrop");
        name = base.clone();
        let mut suffix = 2;
        while layout_path(app, &name)?.exists() {
            name = format!("{base}-{suffix}");
            suffix += 1;
        }
        app_call(
            app,
            json!({"do":"layout.clone","args":{"name":original,"as":name}}),
        )?;
        tree =
            serde_json::from_slice(&fs::read(layout_path(app, &name)?).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
    }
    let path = layout_path(app, &name)?;
    let before = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mode = fs::metadata(&path)
        .map_err(|e| e.to_string())?
        .permissions()
        .mode();
    let wrapped = tree["type"] != "row";
    if wrapped {
        let mut wrapper = json!({"id":"namedrop-dock-row","type":"row","children":[]});
        fn has_id(tree: &Value, id: &str) -> bool {
            tree["id"] == id
                || ["children", "floating"].iter().any(|key| {
                    tree[*key]
                        .as_array()
                        .is_some_and(|children| children.iter().any(|child| has_id(child, id)))
                })
        }
        let mut suffix = 2;
        while has_id(&tree, wrapper["id"].as_str().unwrap()) {
            wrapper["id"] = json!(format!("namedrop-dock-row-{suffix}"));
            suffix += 1;
        }
        for key in ROOT_KEYS {
            if let Some(value) = tree.as_object_mut().and_then(|node| node.remove(*key)) {
                wrapper[*key] = value;
            }
        }
        for key in [
            "theme",
            "colors",
            "font",
            "font_size",
            "font_weight",
            "font_weight_bold",
            "terminal_line_height",
            "terminal_cell_width",
            "terminal_scroll_speed",
            "ui_font",
            "terminal_padding",
            "terminal_opacity",
        ] {
            if let Some(value) = tree.get(key) {
                wrapper[key] = value.clone();
            }
        }
        wrapper["children"].as_array_mut().unwrap().push(tree);
        tree = wrapper;
    }
    tree.get_mut("children").and_then(Value::as_array_mut).ok_or("Layout row has no children")?.push(json!({"id":ID,"type":"block","size":{"px":240},"content":{"mod":"namedrop","props":{"namedropOwner":OWNER}}}));
    let after = if wrapped {
        layout::wrap(&before, &tree)?
    } else {
        layout::render(&before, &tree)?
    };
    state.layouts.insert(
        name.clone(),
        SavedDock {
            before,
            after: after.clone(),
            mode,
            cloned_from: if shipped {
                Some(original.clone())
            } else {
                None
            },
            wrapper: if wrapped {
                tree["id"].as_str().map(str::to_owned)
            } else {
                None
            },
        },
    );
    save_state(app, &state)?;
    layout::write(&path, &after)?;
    let shown = shown_namedrop(app, &name, &tree)?;
    let mut result = json!({"layout":name,"changed":true,"docked":shown,"cloned_from":if name != original {Some(original)} else {None}});
    if !shown {
        result["hint"] = json!(
            "Show Namedrop's hidden panel or select its stack child in the Herdr app's View menu."
        );
    }
    Ok(result)
}
pub fn run(request: DockRequest) -> Result<Value, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is missing")?;
    let app = super::install::app_home_from(&home, |name| std::env::var_os(name))?;
    apply(&app, request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::{
        os::unix::net::UnixListener,
        sync::atomic::{AtomicU64, Ordering},
        thread,
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fn fixture(
        name: &str,
        tree: Value,
        shipped: bool,
        calls: usize,
    ) -> (PathBuf, thread::JoinHandle<Vec<Value>>) {
        let root = std::env::temp_dir().join(format!(
            "nd-dock-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("layouts")).unwrap();
        fs::create_dir_all(root.join("mods/namedrop")).unwrap();
        fs::write(root.join("mods/namedrop/mod.json"), "{}").unwrap();
        fs::write(layout_path(&root, name).unwrap(), tree.to_string()).unwrap();
        fs::write(
            root.join("installed.json"),
            if shipped {
                json!({format!("layout:{name}"):{"json":"hash"}})
            } else {
                json!({})
            }
            .to_string(),
        )
        .unwrap();
        let listener = UnixListener::bind(root.join("herdr-app.sock")).unwrap();
        let app = root.clone();
        let mut current = name.to_owned();
        let handle = thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..calls {
                let (mut socket, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(socket.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let response = if request["status"] == true {
                    json!({"layout":current,"errors":[]})
                } else {
                    let args = &request["args"];
                    if request["do"] == "layout.clone" {
                        let next = args["as"].as_str().unwrap();
                        fs::copy(
                            layout_path(&app, args["name"].as_str().unwrap()).unwrap(),
                            layout_path(&app, next).unwrap(),
                        )
                        .unwrap();
                        current = next.into();
                    } else {
                        assert_eq!(request["do"], "layout.switch");
                        current = args["name"].as_str().unwrap().into();
                    }
                    json!({"ok":true})
                };
                seen.push(request);
                writeln!(socket, "{response}").unwrap();
            }
            seen
        });
        (root, handle)
    }
    fn tree() -> Value {
        json!({"id":"root","type":"row","clicks":{"x":"user"},"options":{"color":"blue"},"children":[{"id":"user","type":"block","content":{"mod":"terminal","props":{"custom":true}}}]})
    }
    #[test]
    fn layout_bytes_and_mode_survive_row_and_wrapper_round_trips() {
        for kind in ["row", "column", "stack", "block"] {
            let (root, server) = fixture("personal", tree(), false, 2);
            let path = layout_path(&root, "personal").unwrap();
            let original = format!(
                "{{\n  \"id\":\"root\", \"type\":\"{kind}\",\n  \"options\":{{\"z-first\":{{\"last\":1,\"first\":2}},\"a-last\":2}},\n  \"titlebar\":\"none\", \"children\":[{{\"type\":\"block\",\"id\":\"user\",\"content\":{{\"mod\":\"terminal\"}}}}]\n}}\n"
            );
            fs::write(&path, &original).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            apply(
                &root,
                DockRequest::Dock {
                    clone_shipped: true,
                },
            )
            .unwrap();
            let docked = fs::read_to_string(&path).unwrap();
            assert!(docked.contains(r#"{"z-first":{"last":1,"first":2},"a-last":2}"#));
            assert!(docked.find("z-first").unwrap() < docked.find("a-last").unwrap());
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
            apply(&root, DockRequest::Undock).unwrap();
            assert_eq!(fs::read(&path).unwrap(), original.as_bytes(), "{kind}");
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
            server.join().unwrap();
            fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn explicit_undock_survives_repeated_installs_until_explicit_dock() {
        let (root, server) = fixture("personal", tree(), false, 6);
        let install = DockRequest::Dock {
            clone_shipped: false,
        };
        let explicit = DockRequest::Dock {
            clone_shipped: true,
        };
        assert_eq!(apply(&root, install).unwrap()["docked"], true);
        assert_eq!(apply(&root, DockRequest::Undock).unwrap()["changed"], true);
        for _ in 0..2 {
            let report = apply(&root, install).unwrap();
            assert_eq!(report["changed"], false);
            assert_eq!(report["docked"], false);
            assert!(report["hint"].as_str().unwrap().contains("by your choice"));
        }
        assert_eq!(apply(&root, explicit).unwrap()["docked"], true);
        assert_eq!(apply(&root, install).unwrap()["docked"], true);
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn shipped_undock_is_a_successful_noop_without_dock_hint() {
        let (root, server) = fixture("main", tree(), true, 1);
        let bytes = fs::read(layout_path(&root, "main").unwrap()).unwrap();
        let report = apply(&root, DockRequest::Undock).unwrap();
        assert_eq!(report["message"], "Nothing to undock");
        assert_eq!(report["changed"], false);
        assert!(report.get("hint").is_none());
        assert_eq!(
            fs::read(layout_path(&root, "main").unwrap()).unwrap(),
            bytes
        );
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn shipped_docking_reuses_an_existing_owned_clone() {
        for journal in [false, true] {
            let (root, server) = fixture("main", tree(), true, 2);
            let candidate = "main-namedrop";
            let mut clone = tree();
            clone["cloned_from"] = json!({"name":"main","version":"0.1.20"});
            clone["children"].as_array_mut().unwrap().push(json!({"id":ID,"type":"block","content":{"mod":"namedrop","props":{"namedropOwner":OWNER}}}));
            let text = clone.to_string();
            fs::write(layout_path(&root, candidate).unwrap(), &text).unwrap();
            if journal {
                let mut state = DockState::default();
                state.layouts.insert(
                    candidate.into(),
                    SavedDock {
                        before: tree().to_string(),
                        after: text.clone(),
                        mode: 0o644,
                        cloned_from: Some("main".into()),
                        wrapper: None,
                    },
                );
                save_state(&root, &state).unwrap();
            }
            let result = apply(
                &root,
                DockRequest::Dock {
                    clone_shipped: true,
                },
            )
            .unwrap();
            assert_eq!(result["layout"], candidate);
            assert_eq!(result["changed"], false);
            assert_eq!(
                fs::read_to_string(layout_path(&root, candidate).unwrap()).unwrap(),
                text
            );
            assert!(!layout_path(&root, "main-namedrop-2").unwrap().exists());
            assert_eq!(server.join().unwrap()[1]["do"], "layout.switch");
            fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn hidden_panels_do_not_prevent_visible_docking_and_floats_do() {
        for hidden in [
            json!({"id":"hidden","type":"block","hidden":true,"content":{"mod":"namedrop"}}),
            json!({"id":"stack","type":"stack","active":"other","children":[{"id":"other","type":"block","content":{"mod":"terminal"}},{"id":"nd","type":"block","content":{"mod":"namedrop"}}]}),
        ] {
            let mut original = tree();
            original["children"].as_array_mut().unwrap().push(hidden);
            let (root, server) = fixture("personal", original, false, 1);
            assert_eq!(
                apply(
                    &root,
                    DockRequest::Dock {
                        clone_shipped: true
                    }
                )
                .unwrap()["docked"],
                true
            );
            let (_, tree) = current_layout(&root, &json!({"layout":"personal"})).unwrap();
            assert!(tree["children"].as_array().unwrap().iter().any(owned));
            server.join().unwrap();
            fs::remove_dir_all(root).unwrap();
        }
        let mut original = tree();
        original["floating"] = json!([{"id":"float","content":{"mod":"namedrop"}}]);
        let (root, server) = fixture("personal", original, false, 1);
        let before = fs::read(layout_path(&root, "personal").unwrap()).unwrap();
        let report = apply(
            &root,
            DockRequest::Dock {
                clone_shipped: true,
            },
        )
        .unwrap();
        assert_eq!(report["changed"], false);
        assert_eq!(report["docked"], true);
        assert_eq!(
            fs::read(layout_path(&root, "personal").unwrap()).unwrap(),
            before
        );
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn docking_requires_the_mod_in_the_target_app_home() {
        let (root, server) = fixture("personal", tree(), false, 0);
        fs::remove_dir_all(root.join("mods")).unwrap();
        let before = fs::read(layout_path(&root, "personal").unwrap()).unwrap();
        assert!(
            apply(
                &root,
                DockRequest::Dock {
                    clone_shipped: true
                }
            )
            .unwrap_err()
            .contains("Install Namedrop")
        );
        assert_eq!(
            fs::read(layout_path(&root, "personal").unwrap()).unwrap(),
            before
        );
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn hidden_owned_panel_reports_how_to_show_it_without_duplication() {
        let mut original = tree();
        original["children"].as_array_mut().unwrap().push(json!({"id":ID,"type":"block","hidden":true,"content":{"mod":"namedrop","props":{"namedropOwner":OWNER}}}));
        let (root, server) = fixture("personal", original, false, 1);
        let path = layout_path(&root, "personal").unwrap();
        let before = fs::read(&path).unwrap();
        let report = apply(
            &root,
            DockRequest::Dock {
                clone_shipped: true,
            },
        )
        .unwrap();
        assert_eq!(report["changed"], false);
        assert_eq!(report["docked"], false);
        assert!(report["hint"].as_str().unwrap().contains("Show Namedrop"));
        assert_eq!(fs::read(path).unwrap(), before);
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn undock_preference_preserves_and_reports_a_foreign_floating_panel() {
        let mut original = tree();
        original["floating"] = json!([{"id":"foreign-float","content":{"mod":"namedrop"}}]);
        let (root, server) = fixture("personal", original, false, 2);
        let path = layout_path(&root, "personal").unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(apply(&root, DockRequest::Undock).unwrap()["docked"], true);
        let report = apply(
            &root,
            DockRequest::Dock {
                clone_shipped: false,
            },
        )
        .unwrap();
        assert_eq!(report["changed"], false);
        assert_eq!(report["docked"], true);
        assert!(dock_state(&root).unwrap().undocked);
        assert_eq!(fs::read(path).unwrap(), before);
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn stacks_choose_the_first_effectively_visible_child_when_active_is_hidden() {
        for saved in [false, true] {
            let (root, server) = fixture("personal", tree(), false, 1);
            let layout = json!({"type":"stack","id":"stack","active":"other","children":[{"id":"other","type":"block","hidden":!saved,"content":{"mod":"terminal"}},{"id":"nd","type":"block","content":{"mod":"namedrop"}}]});
            fs::write(layout_path(&root, "personal").unwrap(), layout.to_string()).unwrap();
            if saved {
                fs::create_dir_all(root.join("layouts/.state")).unwrap();
                fs::write(
                    root.join("layouts/.state/personal.json"),
                    json!({"nodes":{"other":{"hidden":true}}}).to_string(),
                )
                .unwrap();
            }
            let before = fs::read(layout_path(&root, "personal").unwrap()).unwrap();
            let report = apply(
                &root,
                DockRequest::Dock {
                    clone_shipped: true,
                },
            )
            .unwrap();
            assert_eq!(report["changed"], false);
            assert_eq!(report["docked"], true);
            assert_eq!(
                fs::read(layout_path(&root, "personal").unwrap()).unwrap(),
                before
            );
            server.join().unwrap();
            fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn edited_wrapper_undock_keeps_user_changes_and_removes_wrapper() {
        let mut original = tree();
        original["type"] = json!("column");
        let (root, server) = fixture("personal", original, false, 2);
        apply(
            &root,
            DockRequest::Dock {
                clone_shipped: true,
            },
        )
        .unwrap();
        let path = layout_path(&root, "personal").unwrap();
        let mut edited: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        edited["options"]["user-added"] = json!(true);
        edited["children"][0]["clicks"]["x"] = json!("changed");
        fs::write(&path, edited.to_string()).unwrap();
        apply(&root, DockRequest::Undock).unwrap();
        let (_, restored) = current_layout(&root, &json!({"layout":"personal"})).unwrap();
        assert_eq!(restored["type"], "column");
        assert_eq!(restored["id"], "root");
        assert_eq!(restored["options"]["user-added"], true);
        assert_eq!(restored["clicks"]["x"], "changed");
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn undock_retains_a_wrapper_with_new_foreign_content() {
        let mut original = tree();
        original["type"] = json!("column");
        let (root, server) = fixture("personal", original, false, 2);
        apply(
            &root,
            DockRequest::Dock {
                clone_shipped: true,
            },
        )
        .unwrap();
        let path = layout_path(&root, "personal").unwrap();
        let mut edited: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        edited["floating"] = json!([{"id":"foreign-float","content":{"mod":"terminal"}}]);
        fs::write(&path, edited.to_string()).unwrap();
        apply(&root, DockRequest::Undock).unwrap();
        let (_, restored) = current_layout(&root, &json!({"layout":"personal"})).unwrap();
        assert_eq!(restored["floating"], edited["floating"]);
        assert!(!has_owned(&restored));
        assert_eq!(restored["children"].as_array().unwrap().len(), 1);
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn edited_wrapper_undock_preserves_current_raw_option_order() {
        let (root, server) = fixture("personal", tree(), false, 2);
        let path = layout_path(&root, "personal").unwrap();
        fs::write(
            &path,
            r#"{"id":"root","type":"column","options":{"z":1,"a":2},"children":[]}"#,
        )
        .unwrap();
        apply(
            &root,
            DockRequest::Dock {
                clone_shipped: true,
            },
        )
        .unwrap();
        let docked = fs::read_to_string(&path).unwrap();
        assert!(docked.contains(r#"{"z":1,"a":2}"#));
        fs::write(
            &path,
            docked.replace(r#"{"z":1,"a":2}"#, r#"{"a":2,"z":1}"#),
        )
        .unwrap();
        apply(&root, DockRequest::Undock).unwrap();
        let restored = fs::read_to_string(&path).unwrap();
        assert!(restored.contains(r#"{"a":2,"z":1}"#));
        assert!(!restored.contains("namedrop-dock-row"));
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn reordered_wrapper_children_keep_the_survivors_raw_fields() {
        use serde_json::value::RawValue;
        let (root, server) = fixture("personal", tree(), false, 2);
        let path = layout_path(&root, "personal").unwrap();
        fs::write(&path,r#"{"id":"root","type":"column","children":[{"id":"user","type":"block","content":{"mod":"terminal","props":{"options":{"z":1,"a":2}}}}]}"#).unwrap();
        apply(
            &root,
            DockRequest::Dock {
                clone_shipped: true,
            },
        )
        .unwrap();
        let mut fields: BTreeMap<String, Box<RawValue>> =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let mut children: Vec<Box<RawValue>> =
            serde_json::from_str(fields["children"].get()).unwrap();
        children.swap(0, 1);
        fields.insert(
            "children".into(),
            serde_json::value::to_raw_value(&children).unwrap(),
        );
        fs::write(&path, serde_json::to_string(&fields).unwrap()).unwrap();
        apply(&root, DockRequest::Undock).unwrap();
        let restored = fs::read_to_string(&path).unwrap();
        assert!(restored.contains(r#""options":{"z":1,"a":2}"#));
        assert!(!restored.contains("namedrop-dock-row"));
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn a_rejected_layout_cannot_prove_the_panel_is_docked() {
        let (root, server) = fixture(
            "personal",
            json!({"type":"unsupported","content":{"mod":"namedrop"}}),
            false,
            0,
        );
        let status = json!({"layout":"personal","errors":[
            "layouts/personal.json was not applied: unknown variant unsupported"
        ]});
        assert!(current_layout(&root, &status).is_err());
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn personal_dock_repeat_and_undock_preserve_every_foreign_field() {
        let original = tree();
        let (root, server) = fixture("my custom layout", original.clone(), false, 4);
        let dock = DockRequest::Dock {
            clone_shipped: true,
        };
        assert_eq!(apply(&root, dock).unwrap()["changed"], true);
        let bytes = fs::read(layout_path(&root, "my custom layout").unwrap()).unwrap();
        assert_eq!(apply(&root, dock).unwrap()["changed"], false);
        assert_eq!(
            fs::read(layout_path(&root, "my custom layout").unwrap()).unwrap(),
            bytes
        );
        assert_eq!(apply(&root, DockRequest::Undock).unwrap()["changed"], true);
        assert_eq!(
            current_layout(&root, &json!({"layout":"my custom layout"}))
                .unwrap()
                .1,
            original
        );
        assert_eq!(apply(&root, DockRequest::Undock).unwrap()["changed"], false);
        assert!(server.join().unwrap().iter().all(|r| r["status"] == true));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn shipped_is_cloned_but_personal_only_install_leaves_it_untouched() {
        let original = tree();
        let (root, server) = fixture("main", original.clone(), true, 3);
        assert_eq!(
            apply(
                &root,
                DockRequest::Dock {
                    clone_shipped: false
                }
            )
            .unwrap()["changed"],
            false
        );
        let result = apply(
            &root,
            DockRequest::Dock {
                clone_shipped: true,
            },
        )
        .unwrap();
        assert_eq!(result["cloned_from"], "main");
        assert_eq!(
            current_layout(&root, &json!({"layout":"main"})).unwrap().1,
            original
        );
        assert!(contains_namedrop(
            &current_layout(&root, &json!({"layout":"main-namedrop"}))
                .unwrap()
                .1
        ));
        assert_eq!(server.join().unwrap()[2]["do"], "layout.clone");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn column_wrapper_preserves_content_and_root_options() {
        let mut original = tree();
        original["type"] = json!("column");
        original["titlebar"] = json!("none");
        original["theme"] = json!("custom");
        let (root, server) = fixture("terminals", original.clone(), true, 2);
        apply(
            &root,
            DockRequest::Dock {
                clone_shipped: true,
            },
        )
        .unwrap();
        let (_, wrapped) = current_layout(&root, &json!({"layout":"terminals-namedrop"})).unwrap();
        assert_eq!(wrapped["type"], "row");
        assert_eq!(wrapped["options"], original["options"]);
        assert_eq!(wrapped["titlebar"], "none");
        assert_eq!(wrapped["theme"], "custom");
        original.as_object_mut().unwrap().remove("options");
        original.as_object_mut().unwrap().remove("titlebar");
        assert_eq!(wrapped["children"][0], original);
        assert_eq!(wrapped["children"][1]["size"]["px"], 240);
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn foreign_panel_is_neither_duplicated_nor_removed() {
        let mut original = tree();
        original["children"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"mine","content":{"mod":"namedrop"}}));
        let (root, server) = fixture("personal", original.clone(), false, 2);
        assert_eq!(
            apply(
                &root,
                DockRequest::Dock {
                    clone_shipped: true
                }
            )
            .unwrap()["changed"],
            false
        );
        assert_eq!(apply(&root, DockRequest::Undock).unwrap()["changed"], false);
        assert_eq!(
            current_layout(&root, &json!({"layout":"personal"}))
                .unwrap()
                .1,
            original
        );
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn missing_registry_never_edits_known_shipped_layout_and_converted_owned_row_is_preserved() {
        let (root, server) = fixture("main", tree(), true, 1);
        fs::remove_file(root.join("installed.json")).unwrap();
        assert_eq!(
            apply(
                &root,
                DockRequest::Dock {
                    clone_shipped: false
                }
            )
            .unwrap()["changed"],
            false
        );
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        let mut original = tree();
        original["children"].as_array_mut().unwrap().push(json!({"id":ID,"type":"row","content":{"mod":"namedrop","props":{"namedropOwner":OWNER}},"children":[{"id":"precious","content":{"mod":"terminal"}}]}));
        let (root, server) = fixture("personal", original.clone(), false, 1);
        assert_eq!(apply(&root, DockRequest::Undock).unwrap()["changed"], false);
        assert_eq!(
            current_layout(&root, &json!({"layout":"personal"}))
                .unwrap()
                .1,
            original
        );
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn collision_and_invalid_root_fail_before_clone_and_missing_socket_never_starts_app() {
        for mut original in [tree(), json!({"type":"unsupported","children":[]})] {
            if original["type"] == "row" {
                original["children"][0]["id"] = json!(ID);
            }
            let (root, server) = fixture("main", original.clone(), true, 1);
            assert!(
                apply(
                    &root,
                    DockRequest::Dock {
                        clone_shipped: true
                    }
                )
                .is_err()
            );
            assert_eq!(server.join().unwrap().len(), 1);
            fs::remove_file(root.join("herdr-app.sock")).unwrap();
            assert!(apply(&root, DockRequest::Undock).is_err());
            fs::remove_dir_all(root).unwrap();
        }
        assert!(layout_path(Path::new("/tmp"), "../outside").is_err());
    }
}
