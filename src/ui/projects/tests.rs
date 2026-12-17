use super::{Projects, Store};
use gpui::{AppContext, Entity, TestAppContext, WindowHandle};
use gpui_component::Root;
use std::{fs, path::Path};

fn project(path: &Path, title: &str) {
    fs::create_dir(path).unwrap();
    fs::write(path.join("index.html"), "<p>Original scratch project.</p>").unwrap();
    let manifest = serde_json::json!({"title": title, "type": "web", "file": "index.html"});
    fs::write(path.join("project.json"), manifest.to_string()).unwrap();
}

fn panel(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Projects>) {
    cx.update(crate::ui::init);
    let mut panel = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Projects::new(window, cx));
        panel = Some(view.clone());
        Root::new(view, window, cx)
    });
    (window, panel.unwrap())
}

#[gpui::test]
fn imports_the_literal_path(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    project(&scratch.path().join("source"), "Sibling");
    let source = scratch.path().join("source ");
    project(&source, "Selected");
    let (window, panel) = panel(cx);
    window
        .update(cx, |_, window, cx| {
            panel.update(cx, |this, cx| {
                this.store = Some(Store::new(scratch.path().join("data")));
                this.source.update(cx, |input, cx| {
                    input.set_value(source.to_str().unwrap().to_owned(), window, cx);
                });
                this.add(true, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    panel.read_with(cx, |this, _| {
        assert_eq!(this.draft().unwrap().title, "Selected");
    });
}

#[gpui::test]
fn switching_drafts_discards_the_previous_input_history(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let rows = ["First", "Second"].map(|title| {
        let path = scratch.path().join(title);
        project(&path, title);
        let draft = store.import(&path).unwrap();
        (draft.folder.clone(), Ok(draft))
    });
    let (window, panel) = panel(cx);
    window
        .update(cx, |_, window, cx| {
            panel.update(cx, |this, cx| {
                this.store = Some(store);
                this.rows = Vec::from(rows);
                this.select(Some(0), window, cx);
                this.title.update(cx, |input, cx| input.focus(window, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes(window.into(), "ctrl-a x");
    window
        .update(cx, |_, window, cx| {
            panel.update(cx, |this, cx| {
                assert_eq!(this.title.read(cx).value().as_ref(), "x");
                this.select(Some(0), window, cx); // Discard edits.
                this.select(Some(1), window, cx);
                this.title.update(cx, |input, cx| input.focus(window, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes(window.into(), "ctrl-z");
    panel.read_with(cx, |this, cx| {
        assert_eq!(this.title.read(cx).value().as_ref(), "Second")
    });
}
