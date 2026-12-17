use super::{Projects, Store};
use gpui::Focusable as _;
use gpui::{AppContext, Entity, TestAppContext, WindowHandle};
use gpui_component::Root;
use gpui_component::WindowExt as _;
use std::{fs, path::Path};

fn project(path: &Path, title: &str) {
    fs::create_dir(path).unwrap();
    fs::write(path.join("index.html"), "<p>Original scratch project.</p>").unwrap();
    let manifest = serde_json::json!({"title": title, "type": "web", "file": "index.html"});
    fs::write(path.join("project.json"), manifest.to_string()).unwrap();
}

fn panel(cx: &mut TestAppContext, dir: &Path) -> (WindowHandle<Root>, Entity<Projects>) {
    cx.update(crate::ui::init);
    let mut panel = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| {
            Projects::new(
                dir.join("preferences.json"),
                Some(dir.join("data")),
                window,
                cx,
            )
        });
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
    let (window, panel) = panel(cx, scratch.path());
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
    let (window, panel) = panel(cx, scratch.path());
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

/// A panel whose store and preferences live in `scratch`, after its first listing.
fn loaded(
    cx: &mut TestAppContext,
    scratch: &Path,
    editor: &str,
) -> (WindowHandle<Root>, Entity<Projects>) {
    let preferences = scratch.join("preferences.json");
    crate::preferences::Preferences::update(&preferences, |prefs| {
        prefs.editor_command = editor.to_owned();
    })
    .unwrap();
    cx.update(crate::ui::init);
    let mut panel = None;
    let root = scratch.join("data");
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Projects::new(preferences, Some(root), window, cx));
        panel = Some(view.clone());
        Root::new(view, window, cx)
    });
    let panel = panel.unwrap();
    window
        .update(cx, |_, window, cx| {
            panel.update(cx, |this, cx| this.reload(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    (window, panel)
}

fn act(
    cx: &mut TestAppContext,
    window: WindowHandle<Root>,
    panel: &Entity<Projects>,
    action: impl FnOnce(&mut Projects, &mut gpui::Window, &mut gpui::Context<Projects>),
) {
    window
        .update(cx, |_, window, cx| {
            panel.update(cx, |this, cx| action(this, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

fn select_asset(cx: &mut TestAppContext, panel: &Entity<Projects>, path: &str) {
    panel.update(cx, |this, cx| {
        let items = &this.assets.as_ref().unwrap().as_ref().unwrap().items;
        let index = items.iter().position(|asset| asset.path == path).unwrap();
        this.select_asset(index, cx);
    });
}

#[gpui::test]
fn reports_a_missing_editor_in_the_status_line(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    Store::new(scratch.path().join("data"))
        .create_web("Web")
        .unwrap();
    let (window, panel) = loaded(cx, scratch.path(), "/nonexistent/wpe-test-editor --wait");
    act(cx, window, &panel, |this, _, cx| this.open_folder(cx));
    panel.read_with(cx, |this, _| {
        assert!(this.failed && !this.launching);
        assert!(
            this.message.starts_with(
                "Couldn't open the project folder: /nonexistent/wpe-test-editor was not found"
            ),
            "{}",
            this.message
        );
    });
}

#[gpui::test]
fn opens_the_selected_file_with_the_saved_command(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    let draft = Store::new(scratch.path().join("data"))
        .create_web("Web")
        .unwrap();
    let script = scratch.path().join("stub.sh");
    let log = scratch.path().join("argv");
    fs::write(&script, "printf '%s\\n' \"$@\" > \"$1\"\n").unwrap();
    let command = format!("/bin/sh '{}' '{}'", script.display(), log.display());
    let (window, panel) = loaded(cx, scratch.path(), &command);
    select_asset(cx, &panel, "index.html");
    act(cx, window, &panel, |this, _, cx| this.open_asset(cx));
    panel.read_with(cx, |this, _| {
        assert!(!this.failed, "{}", this.message);
        assert_eq!(this.message, "Sent index.html to /bin/sh.");
    });
    assert_eq!(
        fs::read_to_string(log).unwrap(),
        format!(
            "{}\n{}\n",
            scratch.path().join("argv").display(),
            draft.folder.join("index.html").display()
        )
    );
}

#[gpui::test]
fn adds_previews_and_removes_files_after_confirmation(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    let draft = Store::new(scratch.path().join("data"))
        .create_web("Web")
        .unwrap();
    let cover = scratch.path().join("cover.png");
    fs::write(&cover, b"cover").unwrap();
    let (window, panel) = loaded(cx, scratch.path(), "/nonexistent/wpe-test-editor");
    act(cx, window, &panel, |this, window, cx| {
        this.asset_source.update(cx, |input, cx| {
            input.set_value(cover.to_str().unwrap().to_owned(), window, cx);
        });
        this.add_asset(window, cx);
    });
    panel.read_with(cx, |this, cx| {
        assert_eq!(this.message, "Added cover.png.");
        assert_eq!(this.selected_asset().unwrap().path, "cover.png");
        assert!(this.asset_source.read(cx).value().is_empty());
        let assets = this.assets.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(
            assets.unreferenced.as_deref(),
            Some(&["cover.png".to_owned()][..])
        );
    });
    act(cx, window, &panel, |this, window, cx| {
        this.set_preview(window, cx)
    });
    panel.read_with(cx, |this, _| {
        assert_eq!(this.message, "cover.png is now the preview.");
        assert!(this.selected_asset().unwrap().preview);
    });
    act(cx, window, &panel, |this, window, cx| {
        this.remove_asset(window, cx)
    });
    panel.read_with(cx, |this, _| {
        assert!(this.confirm_remove);
        assert!(this.message.starts_with("Remove cover.png?"));
    });
    assert!(draft.folder.join("cover.png").exists());
    select_asset(cx, &panel, "index.html");
    panel.read_with(cx, |this, _| assert!(!this.confirm_remove));
    select_asset(cx, &panel, "cover.png");
    act(cx, window, &panel, |this, window, cx| {
        this.remove_asset(window, cx);
        this.remove_asset(window, cx);
    });
    panel.read_with(cx, |this, _| {
        assert_eq!(this.message, "Removed cover.png.", "{}", this.detail);
        assert_eq!(this.selected_asset().unwrap().path, "index.html");
    });
    assert!(!draft.folder.join("cover.png").exists());
    let manifest = fs::read_to_string(draft.folder.join("project.json")).unwrap();
    assert!(!manifest.contains("preview"), "{manifest}");
}

#[gpui::test]
fn creates_a_web_project_and_saves_only_valid_editor_commands(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    let (window, panel) = loaded(cx, scratch.path(), "xdg-open");
    act(cx, window, &panel, |this, window, cx| {
        this.create_web(window, cx)
    });
    panel.read_with(cx, |this, _| {
        let draft = this.draft().unwrap();
        assert_eq!(
            (draft.kind.as_str(), draft.title.as_str()),
            ("web", super::WEB_TITLE)
        );
        assert_eq!(
            this.message,
            "Web draft created. Open index.html to edit it."
        );
        assert_eq!(this.selected_asset(), None);
        let assets = this.assets.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(assets.items[0].path, "index.html");
    });
    let preferences = scratch.path().join("preferences.json");
    let read = || {
        crate::preferences::Preferences::read(&preferences)
            .unwrap()
            .editor_command
    };
    act(cx, window, &panel, |this, window, cx| {
        this.toggle_editor(window, cx);
        this.editor.update(cx, |input, cx| {
            input.set_value("code 'unclosed", window, cx)
        });
        this.save_editor(false, window, cx);
    });
    panel.read_with(cx, |this, _| {
        assert!(this.failed);
        assert!(
            this.message.starts_with("Editor command not saved"),
            "{}",
            this.message
        );
    });
    assert_eq!(read(), "xdg-open");
    act(cx, window, &panel, |this, window, cx| {
        this.editor.update(cx, |input, cx| {
            input.set_value("  code --new-window ", window, cx)
        });
        this.save_editor(false, window, cx);
    });
    assert_eq!(read(), "code --new-window");
    panel.read_with(cx, |this, _| {
        assert_eq!(this.editor_command, "code --new-window")
    });
    act(cx, window, &panel, |this, window, cx| {
        this.save_editor(true, window, cx)
    });
    assert_eq!(read(), "xdg-open");
}

/// Replays the GUI script's keyboard plan against the whole gallery, so the
/// focus order it relies on is proven without a compositor. Set
/// WPE_PLAN_TRACE=1 to print where focus lands after every key.
#[gpui::test]
fn keyboard_plan_for_the_gui_check(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    let fixtures = scratch.path().join("fixtures");
    fs::create_dir(&fixtures).unwrap();
    fs::write(fixtures.join("cover.png"), b"cover").unwrap();
    fs::write(fixtures.join("notes.txt"), b"notes").unwrap();
    let script = fixtures.join("editor.sh");
    let log = fixtures.join("editor.log");
    fs::write(&script, "printf '%s\\n' \"$2\" >> \"$1\"\n").unwrap();
    let env = crate::tests::test_env(scratch.path());
    crate::preferences::Preferences::update(&env.preferences_path, |prefs| {
        prefs.editor_command = format!("/bin/sh '{}' '{}'", script.display(), log.display());
    })
    .unwrap();
    let (window, _) = crate::tests::open_gallery(cx, Vec::new(), Vec::new(), None, env);
    let mut view = gpui::VisualTestContext::from_window(window.into(), cx);
    view.run_until_parked();
    let plan: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/gui_local_projects.json")).unwrap();
    let mut statuses = Vec::new();
    for step in plan["steps"].as_array().unwrap() {
        let note = step["note"].as_str().unwrap();
        if let Some(keys) = step["keys"].as_str() {
            for key in keys.split(' ') {
                // Like GPUI on Linux, named keys carry no text (the test
                // harness would type a newline for Enter), and each key is
                // released, which is when buttons click.
                let keystroke = gpui::Keystroke::parse(key).unwrap();
                view.simulate_event(gpui::KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                });
                view.simulate_event(gpui::KeyUpEvent { keystroke });
                view.run_until_parked();
                if std::env::var_os("WPE_PLAN_TRACE").is_some() {
                    eprintln!("  {key}: {}", describe_focus(&mut view));
                }
            }
        }
        if let Some(text) = step["text"].as_str() {
            let text = text.replace("{fixtures}", fixtures.to_str().unwrap());
            view.simulate_input(&text);
            view.run_until_parked();
        }
        let status = super::OPENED.with(|opened| {
            let panel = opened.borrow().clone()?.upgrade()?;
            Some(panel.read_with(&view, |this, _| (this.failed, this.message.clone())))
        });
        statuses.push((note.to_owned(), status));
    }
    check_gui_results(&scratch.path().join("data"), &fixtures, &log);
    let status = |prefix: &str| {
        statuses
            .iter()
            .find(|(note, _)| note.starts_with(prefix))
            .and_then(|(_, status)| status.clone())
            .unwrap()
    };
    assert_eq!(
        status("Escape keeps the file"),
        (false, String::new()),
        "Escape must cancel the confirmation, not close the dialog"
    );
    let failure = statuses
        .iter()
        .find(|(note, _)| note.starts_with("Open folder with the missing program"))
        .and_then(|(_, status)| status.clone())
        .unwrap();
    assert!(failure.0);
    assert!(
        failure.1.starts_with(
            "Couldn't open the project folder: /nonexistent/wpe-test-editor was not found"
        ),
        "{}",
        failure.1
    );
    let preferences =
        crate::preferences::Preferences::read(&scratch.path().join("preferences.json")).unwrap();
    assert_eq!(preferences.editor_command, "/nonexistent/wpe-test-editor");
    view.update(|window, cx| assert!(!window.has_active_dialog(cx)));
}

fn describe_focus(view: &mut gpui::VisualTestContext) -> String {
    let panel =
        super::OPENED.with(|opened| opened.borrow().clone().and_then(|weak| weak.upgrade()));
    view.update(|window, cx| {
        let Some(panel) = panel else {
            return "no panel".into();
        };
        let this = panel.read(cx);
        for (name, input) in [
            ("source", &this.source),
            ("title", &this.title),
            ("description", &this.description),
            ("asset_source", &this.asset_source),
            ("editor", &this.editor),
        ] {
            if input.read(cx).focus_handle(cx).is_focused(window) {
                return format!("{name} | {}", this.message);
            }
        }
        format!("other {:?} | {}", window.context_stack(), this.message)
    })
}

/// The on-disk outcome tests/gui_local_projects.py also checks.
fn check_gui_results(data: &Path, fixtures: &Path, log: &Path) {
    let drafts: Vec<_> = fs::read_dir(data.join("projects"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(drafts.len(), 1, "{drafts:?}");
    let draft = &drafts[0];
    let mut files: Vec<_> = fs::read_dir(draft)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["cover.png", "index.html", "project.json"]);
    assert!(fixtures.join("notes.txt").exists());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(draft.join("project.json")).unwrap()).unwrap();
    assert_eq!(manifest["type"], "web");
    assert_eq!(manifest["preview"], "cover.png");
    assert_eq!(fs::read(draft.join("cover.png")).unwrap(), b"cover");
    assert!(fixtures.join("cover.png").exists());
    assert_eq!(
        fs::read_to_string(log).unwrap(),
        format!(
            "{}\n{}\n",
            draft.display(),
            draft.join("index.html").display()
        )
    );
    let exports: Vec<_> = fs::read_dir(data.join("exports"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(exports.len(), 1);
    assert!(exports[0].join("cover.png").is_file() && exports[0].join("index.html").is_file());
}

#[gpui::test]
fn shows_the_end_of_a_failed_editor_output(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    Store::new(scratch.path().join("data"))
        .create_web("Web")
        .unwrap();
    let script = scratch.path().join("fail.sh");
    fs::write(&script, "echo first >&2\necho 'second line' >&2\nexit 4\n").unwrap();
    let command = format!("/bin/sh '{}'", script.display());
    let (window, panel) = loaded(cx, scratch.path(), &command);
    act(cx, window, &panel, |this, _, cx| this.open_folder(cx));
    let view = gpui::VisualTestContext::from_window(window.into(), cx);
    view.run_until_parked();
    panel.read_with(&view, |this, _| {
        assert!(this.failed);
        assert_eq!(
            this.message,
            "Couldn't open the project folder: /bin/sh exited with status 4"
        );
        assert_eq!(this.detail, "first\nsecond line");
    });
}

#[gpui::test]
fn replaces_the_selected_file_and_keeps_focus_on_the_path_field(cx: &mut TestAppContext) {
    let scratch = tempfile::tempdir().unwrap();
    let draft = Store::new(scratch.path().join("data"))
        .create_web("Web")
        .unwrap();
    let page = scratch.path().join("page.html");
    fs::write(&page, b"<p>Replaced</p>").unwrap();
    let (window, panel) = loaded(cx, scratch.path(), "/nonexistent/wpe-test-editor");
    select_asset(cx, &panel, "index.html");
    act(cx, window, &panel, |this, window, cx| {
        this.asset_source.update(cx, |input, cx| {
            input.set_value(page.to_str().unwrap().to_owned(), window, cx);
        });
        this.replace_asset(window, cx);
    });
    window
        .update(cx, |_, window, cx| {
            panel.update(cx, |this, cx| {
                assert_eq!(this.message, "Replaced index.html.");
                assert_eq!(this.selected_asset().unwrap().path, "index.html");
                let field = this.asset_source.read(cx);
                assert!(field.value().is_empty());
                assert!(gpui::Focusable::focus_handle(field, cx).is_focused(window));
            });
        })
        .unwrap();
    assert_eq!(
        fs::read(draft.folder.join("index.html")).unwrap(),
        b"<p>Replaced</p>"
    );
    assert!(page.exists());
}

/// Issue #23: moving focus to any control of the Local projects dialog, by
/// Tab, Shift+Tab or a button that focuses a new field, scrolls it fully into
/// view, including rows of the nested project and file lists.
#[gpui::test]
fn focus_scrolls_hidden_controls_into_view(cx: &mut TestAppContext) {
    use gpui::{px, size};

    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    for index in 0..9 {
        let draft = store.create_web(&format!("Web {index}")).unwrap();
        for file in 0..12 {
            fs::write(draft.folder.join(format!("extra-{file}.txt")), "x").unwrap();
        }
    }
    let env = crate::tests::test_env(scratch.path());
    let (window, _) = crate::tests::open_gallery(cx, Vec::new(), Vec::new(), None, env);
    let mut view = gpui::VisualTestContext::from_window(window.into(), cx);
    view.simulate_resize(size(px(1280.), px(600.)));
    view.run_until_parked();
    view.simulate_keystrokes("ctrl-shift-j");
    view.run_until_parked();
    let panel = super::OPENED
        .with(|opened| opened.borrow().clone().and_then(|weak| weak.upgrade()))
        .unwrap();
    view.update(|window, cx| panel.update(cx, |this, cx| this.select(Some(0), window, cx)));
    view.run_until_parked();
    // A selected file enables the file action buttons.
    let assets = view.update(|_, cx| {
        panel.update(cx, |this, cx| {
            let items = &this.assets.as_ref().unwrap().as_ref().unwrap().items;
            let index = items.iter().position(|asset| asset.path == "index.html");
            let count = items.len();
            this.select_asset(index.unwrap(), cx);
            count
        })
    });
    view.run_until_parked();
    let content = view.debug_bounds("local-project-content").unwrap();
    assert!(
        content.size.height < px(420.),
        "the content must scroll at this height: {content:?}"
    );

    // The button focuses the Editor command field it has just added at the bottom.
    view.update(|window, cx| panel.update(cx, |this, cx| this.toggle_editor(window, cx)));
    view.run_until_parked();
    let (name, field) = view
        .update(|window, _| crate::ui::focus_scroll::focused_target(window))
        .unwrap();
    assert_eq!(name, "projects/field-Editor command");
    let content = view.debug_bounds("local-project-content").unwrap();
    assert!(
        field.top() >= content.top() - px(0.5) && field.bottom() <= content.bottom() + px(0.5),
        "{field:?} outside {content:?}"
    );

    view.update(|window, cx| {
        panel.update(cx, |this, cx| {
            this.source.update(cx, |input, cx| input.focus(window, cx))
        })
    });
    view.run_until_parked();
    // Each list row must also be inside its own list's viewport.
    let mut list_rows = |name: &str, view: &mut gpui::VisualTestContext| {
        let row = |prefix: &str| {
            name.strip_prefix(prefix)
                .is_some_and(|index| index.parse::<usize>().is_ok())
        };
        let (list, cap) = if row("projects/project-") {
            ("local-project-list", px(112.))
        } else if row("projects/asset-") {
            ("project-asset-list", px(140.))
        } else {
            return None;
        };
        let bounds = view.debug_bounds(list).unwrap();
        assert!(
            bounds.size.height <= cap + px(0.5),
            "{list} {bounds:?} exceeds {cap:?}"
        );
        Some(bounds)
    };
    let presses = 2 * (9 + assets + 20);
    let mut reached = crate::tests::tab_through_area(
        &mut view,
        "tab",
        "local-project-content",
        presses,
        &mut list_rows,
    );
    reached.extend(crate::tests::tab_through_area(
        &mut view,
        "shift-tab",
        "local-project-content",
        presses,
        &mut list_rows,
    ));
    let last_asset = format!("projects/asset-{}", assets - 1);
    for name in [
        "projects/field-Local file or project folder",
        "projects/project-0",
        "projects/project-8",
        "projects/field-Title",
        "projects/asset-0",
        &last_asset,
        "projects/asset-actions",
        "projects/field-File to add or replace with",
        "projects/editor-toggle",
        "projects/editor-actions",
    ] {
        assert!(
            reached.iter().any(|reached| reached == name),
            "Tab never reached {name}: {reached:?}"
        );
    }
}
