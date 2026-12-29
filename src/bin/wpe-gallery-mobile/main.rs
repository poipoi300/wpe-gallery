//! WPE Gallery in a single, touch-first window. The desktop binary, renderer
//! service and Steam library remain separate from mobile assignments.
mod backend;
mod catalog;
mod controls;
mod grid;
mod inspector;
mod playback;
mod resample;
mod settings;
mod steam;
#[path = "../../surface.rs"]
mod surface;
mod sync;
mod touch;
mod viewport;
mod widgets;

use anyhow::Result;
use backend::{Picture, Workers};
use catalog::Library;
use gpui::{prelude::*, *};
use gpui_component::{
    Root,
    input::{InputEvent, InputState},
};
use settings::{Assignments, Favourites, Selection};
use std::{collections::HashMap, path::PathBuf, time::Duration};
use wpe_gallery::{browse, collections::Collections, properties::Definition};

const APP_ID: &str = "org.nx.WallpaperGallery";

#[derive(Clone, Copy, PartialEq)]
enum Sheet {
    Adjust,
    Color(usize),
    Choice(usize),
    Crop,
    Target,
    SelectSaved,
    Artwork,
}

struct Editor {
    index: usize,
    settings: Selection,
    lock_settings: Option<Selection>,
    controls: Vec<Definition>,
    picture: Option<Picture>,
    spill: Option<Picture>,
    adjustment_scroll: ScrollHandle,
    preview: Option<Task<()>>,
    playback: Option<playback::Playback>,
    saving: Option<Task<()>>,
    error: Option<&'static str>,
    sheet: Option<Sheet>,
}

struct Tile {
    image: Option<Picture>,
    light: Option<Picture>,
    used: u64,
}

struct Gallery {
    root: PathBuf,
    viewport: viewport::Viewport,
    library: Library,
    assignments: Assignments,
    collections: Collections,
    workers: Workers,
    tiles: HashMap<usize, Tile>,
    loading_tiles: HashMap<usize, Task<()>>,
    frame: u64,
    loading: Option<Task<()>>,
    pending_refresh: bool,
    watch: Option<steam::Watch>,
    steam_items: Vec<steam::SteamItem>,
    sync: sync::State,
    saved_notice: Option<String>,
    status: Option<String>,
    focus: FocusHandle,
    search: Entity<InputState>,
    _subscription: Subscription,
    _activation: Subscription,
    query: browse::Query,
    sort: browse::Sort,
    assigned_only: bool,
    visible: Vec<usize>,
    editor: Option<Editor>,
    grid: UniformListScrollHandle,
    panel: ScrollHandle,
    gestures: touch::Gestures,
}

impl Gallery {
    fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search by title or tag"));
        let subscription =
            cx.subscribe_in(
                &search,
                window,
                |this, search, event, window, cx| match event {
                    InputEvent::Change => {
                        this.query.text = search.read(cx).value().to_string();
                        this.filter(true, cx);
                    }
                    InputEvent::PressEnter { .. } => this.focus.focus(window),
                    _ => {}
                },
            );
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.sync_focus(window.is_window_active(), cx);
            if !window.is_window_active() {
                this.pause(cx);
                this.gestures.stop();
            }
        });
        let watch = steam::Watch::start(root.clone(), cx).ok();
        let mut gallery = Self {
            root,
            viewport: viewport::Viewport::current(window, cx),
            library: Library::default(),
            assignments: Assignments::default(),
            collections: Collections::default(),
            workers: Workers::new(),
            tiles: HashMap::new(),
            loading_tiles: HashMap::new(),
            frame: 0,
            loading: None,
            pending_refresh: false,
            watch,
            steam_items: Vec::new(),
            sync: sync::State::default(),
            saved_notice: None,
            status: None,
            focus,
            search,
            _subscription: subscription,
            _activation: activation,
            query: browse::Query::default(),
            sort: browse::Sort::default(),
            assigned_only: false,
            visible: Vec::new(),
            editor: None,
            grid: UniformListScrollHandle::new(),
            panel: ScrollHandle::new(),
            gestures: touch::Gestures::default(),
        };
        gallery.refresh(cx);
        gallery
    }

    fn changed(&mut self, items: Vec<steam::SteamItem>, cx: &mut Context<Self>) {
        self.steam_items = items;
        let removed = self.editor.as_ref().is_some_and(|e| {
            e.saving.is_none()
                && e.settings
                    .project
                    .strip_prefix("steam-")
                    .is_some_and(|id| !self.steam_items.iter().any(|item| item.id == id))
        });
        if removed {
            self.close_editor(None, cx);
        }
        self.refresh(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        // Drop and restart the watcher so newly mounted Steam libraries or
        // recovered inotify watches trigger an immediate fresh Workshop scan.
        self.watch = None;
        self.watch = steam::Watch::start(self.root.clone(), cx).ok();
        self.saved_notice = None;
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading.is_some() || self.editor.is_some() {
            self.pending_refresh = true;
            return;
        }
        self.pending_refresh = false;
        self.status = None;
        let rescan_steam = self.watch.is_none();
        let steam = self.steam_items.clone();
        let root = self.root.clone();
        let scan = cx.background_executor().spawn(async move {
            let steam = if rescan_steam {
                steam::library()
            } else {
                steam
            };
            (
                catalog::scan(&root, &steam),
                Assignments::read(&root),
                Favourites::read(&root),
            )
        });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let (result, assignments, favourites) = scan.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                if this.pending_refresh {
                    this.refresh(cx);
                    return;
                }
                match result {
                    Ok(library) => {
                        this.loading_tiles.clear();
                        for (_, tile) in this.tiles.drain() {
                            tile.release(cx);
                        }
                        this.library = library;
                        this.status = match this.library.skipped {
                            0 => None,
                            1 => Some("One project could not be opened.".into()),
                            count => Some(format!("{count} projects could not be opened.")),
                        };
                        match assignments {
                            Ok(data) => this.assignments = data,
                            Err(_) => {
                                this.status = Some("Could not read home and lock settings.".into())
                            }
                        }
                        match favourites {
                            Ok(data) => this.collections.favourites = data.0,
                            Err(_) => this.status = Some("Could not read favourites.".into()),
                        }
                        this.filter(true, cx);
                    }
                    Err(_) => {
                        this.status =
                            Some("Could not open the library. Check access and refresh.".into());
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn filter(&mut self, reset: bool, cx: &mut Context<Self>) {
        self.visible = browse::visible(
            &self.library.items,
            |i| !self.assigned_only || self.assignments.badge(&self.library.items[i].id).is_some(),
            &self.collections,
            &self.query,
            self.sort,
        );
        // Stable within each group: prefer usable items and direct title
        // matches to incidental mentions in tags and descriptions.
        let query = self.query.text.trim().to_lowercase();
        self.visible.sort_by_key(|&i| {
            let item = &self.library.items[i];
            (
                item.unsupported.is_some(),
                !query.is_empty() && item.meta.title_lower != query,
                !item.meta.title_lower.contains(&query),
            )
        });
        if reset {
            self.gestures.stop();
            self.grid = UniformListScrollHandle::new();
        }
        cx.notify();
    }

    fn open(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading.is_some() || self.editor.is_some() {
            return;
        }
        let Some(item) = self.library.items.get(index) else {
            return;
        };
        self.gestures.stop();
        self.focus.focus(window);
        let controls = catalog::controls(item);
        let (settings, lock_settings) = self.assignments.for_project(&item.id, &controls);
        let choose = lock_settings.is_some();
        self.status = None;
        self.editor = Some(Editor {
            index,
            controls,
            settings,
            lock_settings,
            picture: None,
            spill: None,
            adjustment_scroll: ScrollHandle::new(),
            preview: None,
            playback: None,
            saving: None,
            error: None,
            sheet: choose.then_some(Sheet::SelectSaved),
        });
        if !choose {
            self.render_frame(false, cx);
        }
        cx.notify();
    }

    fn render_frame(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if self.library.items[editor.index].unsupported.is_some() {
            return;
        }
        editor.error = None;
        let selection = editor.settings.clone();
        editor.preview = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(280))
                    .await;
            }
            let Ok(answer) = this.update(cx, |this, _| this.workers.preview(selection.clone()))
            else {
                return;
            };
            let result = answer.receive().await;
            let _ = this.update(cx, |this, cx| {
                let Some(editor) = &mut this.editor else {
                    return;
                };
                if editor.settings.project != selection.project
                    || editor.settings.properties != selection.properties
                {
                    return;
                }
                editor.preview = None;
                match result {
                    Ok(image) => {
                        if let Some(old) = editor.spill.replace(surface::surround(&image)) {
                            cx.drop_image(old, None);
                        }
                        if let Some(old) = editor.picture.replace(image) {
                            cx.drop_image(old, None);
                        }
                    }
                    Err(err) if backend::missing(&err) => {
                        editor.error = Some("Install nx-wall to preview and set wallpapers.")
                    }
                    _ => editor.error = Some("The renderer could not preview this wallpaper."),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn show(&mut self, sheet: Option<Sheet>, cx: &mut Context<Self>) {
        if !matches!(sheet, None | Some(Sheet::Artwork)) {
            self.pause(cx);
        }
        if let Some(editor) = &mut self.editor
            && editor.saving.is_none()
        {
            self.gestures.stop();
            self.panel = if sheet == Some(Sheet::Adjust) {
                editor.adjustment_scroll.clone()
            } else {
                ScrollHandle::new()
            };
            editor.sheet = sheet;
            self.status = None;
            cx.notify();
        }
    }

    fn close_editor(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.pause(cx);
        self.gestures.stop();
        if let Some(editor) = self.editor.take() {
            for image in [editor.picture, editor.spill].into_iter().flatten() {
                cx.drop_image(image, window.as_deref_mut());
            }
        }
        self.status = None;
        if self.pending_refresh {
            self.refresh(cx);
        }
        self.filter(false, cx);
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            if editor.saving.is_some() {
                return;
            }
            match editor.sheet {
                Some(Sheet::Color(_) | Sheet::Choice(_)) => self.show(Some(Sheet::Adjust), cx),
                Some(sheet) if sheet != Sheet::SelectSaved => self.show(None, cx),
                _ => self.close_editor(Some(window), cx),
            }
        } else if self.sync.open {
            self.sync_back(cx);
        } else if !self.query.text.is_empty() {
            self.search
                .update(cx, |input, cx| input.set_value("", window, cx));
        } else {
            self.focus.focus(window);
        }
    }

    fn favourite(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else { return };
        let id = editor.settings.project.clone();
        let root = self.root.clone();
        let job = cx
            .background_executor()
            .spawn(async move { Favourites::toggle(&root, &id) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(data) => this.collections.favourites = data.0,
                    Err(_) => this.status = Some("Could not save favourites.".into()),
                }
                this.filter(false, cx);
            });
        })
        .detach();
    }

    fn apply(&mut self, target: &'static str, cx: &mut Context<Self>) {
        let Some(e) = &mut self.editor else { return };
        if e.sheet != Some(Sheet::Target)
            || e.saving.is_some()
            || e.preview.is_some()
            || e.picture.is_none()
            || e.error.is_some()
            || self.library.items[e.index].unsupported.is_some()
        {
            return;
        }
        let settings = e.settings.clone();
        let output = self.viewport.output();
        let root = self.root.clone();
        self.status = None;
        let work = cx.background_executor().spawn(async move {
            backend::apply(target, &settings, output)
                .map(|outcome| (outcome, Assignments::read(&root)))
        });
        e.saving = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                let Some(editor) = this.editor.as_mut() else {
                    return;
                };
                editor.saving = None;
                match result {
                    Ok((applied, assignments)) => {
                        let mut message = applied.message(target).to_string();
                        match assignments {
                            Ok(data) => this.assignments = data,
                            Err(_) => message.push_str(" Refresh to reload your assignments."),
                        }
                        this.saved_notice = Some(message);
                        this.close_editor(None, cx);
                    }
                    Err(err) => {
                        this.status = Some(if backend::missing(&err) {
                            "Install nx-wall to set wallpapers.".into()
                        } else {
                            "Could not set wallpaper. Check the service and try again.".into()
                        });
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = viewport::Viewport::current(window, cx);
        if self.viewport != viewport {
            self.viewport = viewport;
            self.gestures.stop();
            self.pause(cx);
        }
        self.frame = self.frame.wrapping_add(1);
        self.gestures.targets.borrow_mut().clear();
        let body = if self.editor.is_some() {
            self.inspector(window, cx)
        } else if self.sync.open {
            self.sync_page(cx)
        } else {
            self.browse(window, cx)
        };
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(widgets::CANVAS))
            .font_family("Inter")
            .text_color(rgb(widgets::INK))
            .text_size(px(16.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "escape" | "back" | "xf86back")
                    && !event.is_held
                {
                    this.back(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| this.back(window, cx)),
            )
            .child(body)
            .child(self.input_layer(cx))
    }
}

fn main() -> Result<()> {
    let root = catalog::root()?;
    if std::env::args().nth(1).as_deref() == Some("--check-library") {
        let lib = catalog::scan(&root, &steam::library())?;
        let supported = lib.items.iter().filter(|p| p.unsupported.is_none()).count();
        let controls: usize = lib.items.iter().map(|p| catalog::controls(p).len()).sum();
        println!(
            "projects={} supported={supported} controls={controls} skipped={}",
            lib.items.len(),
            lib.skipped
        );
        return Ok(());
    }
    Application::new()
        .with_assets(widgets::Assets)
        .run(move |cx| {
            widgets::init(cx);
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            // Wayland can announce outputs after a client opens its first
            // window. Keep the initial buffer small until configure arrives.
            let initial = cx
                .primary_display()
                .or_else(|| cx.displays().into_iter().next())
                .map(|display| display.default_bounds())
                .unwrap_or_else(|| Bounds::centered(None, size(px(360.), px(640.)), cx));
            let result = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Maximized(initial)),
                    app_id: Some(APP_ID.into()),
                    titlebar: Some(TitlebarOptions {
                        title: Some("WPE Gallery".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    let gallery = cx.new(|cx| Gallery::new(root, window, cx));
                    cx.new(|cx| Root::new(gallery, window, cx))
                },
            );
            if let Err(err) = result {
                eprintln!("Could not open gallery: {err}");
                cx.quit();
            } else {
                cx.activate(true);
            }
        });
    Ok(())
}
