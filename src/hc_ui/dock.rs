//! Personal-layout docking through the running app's control socket.
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const OWNER: &str = "namedrop-dock-v1";
const ID: &str = "namedrop-owned-dock";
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
}
fn owned(tree: &Value) -> bool {
    tree["type"] == "block"
        && tree["id"] == ID
        && tree["content"]["mod"] == "namedrop"
        && tree["content"]["props"]["namedropOwner"] == OWNER
}
fn remove_owned(tree: &mut Value) -> bool {
    let mut changed = false;
    if let Some(children) = tree.get_mut("children").and_then(Value::as_array_mut) {
        children.retain(|child| {
            let keep = !owned(child);
            changed |= !keep;
            keep
        });
        for child in children {
            changed |= remove_owned(child);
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
pub fn apply(app: &Path, request: DockRequest) -> Result<Value, String> {
    let status = app_call(app, json!({"status":true}))?;
    let (mut name, mut tree) = current_layout(app, &status)?;
    let original = name.clone();
    let docking = matches!(request, DockRequest::Dock { .. });
    if docking && contains_namedrop(&tree) {
        return Ok(json!({"layout":name,"changed":false,"docked":true}));
    }
    if docking {
        if !matches!(
            tree["type"].as_str(),
            Some("row" | "column" | "stack" | "block")
        ) {
            return Err("Docking needs a supported layout tree".into());
        }
        fn collision(tree: &Value) -> bool {
            tree["id"] == ID
                || tree["children"]
                    .as_array()
                    .is_some_and(|children| children.iter().any(collision))
        }
        if collision(&tree) {
            return Err("The layout already uses Namedrop's reserved dock ID".into());
        }
    }
    let installed = super::install::read_json(&app.join("installed.json"))?;
    let shipped = installed.get(format!("layout:{name}")).is_some()
        || (!app.join("installed.json").exists()
            && matches!(name.as_str(), "main" | "terminals" | "win98"));
    if shipped {
        if !matches!(
            request,
            DockRequest::Dock {
                clone_shipped: true
            }
        ) {
            return Ok(
                json!({"layout":name,"changed":false,"docked":false,"hint":"Open Namedrop from the command palette and click Dock on the right, or run namedrop hc dock."}),
            );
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
    if docking && tree["type"] != "row" {
        let mut wrapper = json!({"id":"namedrop-dock-row","type":"row","children":[]});
        fn has_id(tree: &Value, id: &str) -> bool {
            tree["id"] == id
                || tree["children"]
                    .as_array()
                    .is_some_and(|children| children.iter().any(|child| has_id(child, id)))
        }
        let mut suffix = 2;
        while has_id(&tree, wrapper["id"].as_str().unwrap()) {
            wrapper["id"] = json!(format!("namedrop-dock-row-{suffix}"));
            suffix += 1;
        }
        // These settings apply only at the layout root. Keep all other node data intact.
        for key in [
            "options",
            "cloned_from",
            "titlebar",
            "traffic_lights",
            "preview",
            "terminal_menu",
            "link_handlers",
            "toast",
            "window_blur",
        ] {
            if let Some(value) = tree.as_object_mut().and_then(|node| node.remove(key)) {
                wrapper[key] = value;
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
    let changed = if docking {
        tree.get_mut("children").and_then(Value::as_array_mut).ok_or("Layout row has no children")?.push(json!({"id":ID,"type":"block","size":{"px":240},"content":{"mod":"namedrop","props":{"namedropOwner":OWNER}}}));
        true
    } else {
        remove_owned(&mut tree)
    };
    if changed {
        let path = layout_path(app, &name)?;
        crate::installed_runtime::retirement::atomic_json(&path, &tree)
            .map_err(|error| format!("Writing layout: {error}"))?;
    }
    Ok(
        json!({"layout":name,"changed":changed,"docked":contains_namedrop(&tree),"cloned_from":if name != original {Some(original)} else {None}}),
    )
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
