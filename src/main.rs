use wpe_gallery::{backend, browse, collections, library, media, properties, renderer, safety};
mod gallery_automation;
mod grid;
mod preferences;
mod preview;
mod surface;
mod title;
mod ui;
mod verification;
use anyhow::Context as _;
use futures::StreamExt as _;
use gpui::*;
use gpui_component::{
    Root, VirtualListScrollHandle,
    input::{InputEvent, InputState},
};
use preferences::Preferences;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use verification::Verification;

type ScanFn = dyn Fn(&AtomicBool) -> (Vec<library::Wallpaper>, Vec<library::Skipped>) + Send + Sync;
type VerifyFn =
    dyn Fn(Vec<(String, PathBuf)>, futures::channel::mpsc::UnboundedSender<Update>) + Send + Sync;
type RendererProbeFn = dyn Fn() -> renderer::compat::RendererDiagnostic + Send + Sync;
type GapsProbeFn = dyn Fn() -> renderer::capabilities::RendererGaps + Send + Sync;
type PlaybackProbeFn = dyn Fn() -> anyhow::Result<renderer::playback::Capabilities> + Send + Sync;
#[cfg(target_os = "linux")]
type AudioProbeFn = dyn Fn() -> renderer::audio::Status + Send + Sync;

#[derive(Clone)]
struct GalleryEnv {
    collections_path: PathBuf,
    preferences_path: PathBuf,
    properties_path: PathBuf,
    playback_path: PathBuf,
    assignments_path: PathBuf,
    /// Local project store folder; `None` uses the user's data folder.
    projects_root: Option<PathBuf>,
    scanner: Arc<ScanFn>,
    verifier: Arc<VerifyFn>,
    renderer_probe: Arc<RendererProbeFn>,
    gaps_probe: Arc<GapsProbeFn>,
    playback_probe: Arc<PlaybackProbeFn>,
    #[cfg(target_os = "linux")]
    audio_probe: Arc<AudioProbeFn>,
}

impl GalleryEnv {
    fn live() -> Self {
        Self {
            collections_path: collections::path(),
            preferences_path: Preferences::path(),
            properties_path: properties::path(),
            playback_path: renderer::playback::Settings::path(),
            assignments_path: library::config_path(),
            projects_root: None,
            scanner: Arc::new(library::scan_with_cancel),
            verifier: Arc::new(verify_all),
            renderer_probe: Arc::new(renderer::compat::diagnose_default),
            gaps_probe: Arc::new(renderer::capabilities::probe_default),
            playback_probe: Arc::new(renderer::playback::Capabilities::probe),
            #[cfg(target_os = "linux")]
            audio_probe: Arc::new(renderer::audio::probe),
        }
    }
}

struct Gallery {
    items: Vec<library::Wallpaper>,
    skipped: Vec<library::Skipped>,
    outputs: Vec<backend::Output>,
    output: Option<backend::OutputKey>,
    display_mode_draft: Option<Option<library::GroupMode>>,
    assignments: library::Config,
    property_editor: ui::PropertyEditor,
    prefs: Preferences,
    env: GalleryEnv,
    // Actual sidebar width after the Kit split has laid out or clamped its panels.
    sidebar_width: f32,
    selected: usize,
    status: String,
    busy: bool,
    automation: gallery_automation::Automation,
    pool: preview::Pool,
    thumbnails: HashMap<usize, Thumbnail>,
    // In-flight thumbnail decodes. Dropping a task cancels its queued decode.
    thumbnail_tasks: HashMap<usize, Task<()>>,
    // Indices the grid asked for since the last render; decodes for anything
    // else (scrolled away) are cancelled at the next render.
    requested: HashSet<usize>,
    // Render counter; thumbnails record the last frame that used them.
    frame: u64,
    // Frames of the selected preview and the one on screen.
    large: preview::Frames,
    large_frame: usize,
    generation: usize,
    library_generation: u64,
    refresh_generation: u64,
    refresh_cancel: Option<Arc<AtomicBool>>,
    refresh_task: Option<Task<()>>,
    refreshing: bool,
    large_task: Option<Task<()>>,
    animation: Option<Task<()>>,
    window_active: bool,
    preview_visible: bool,
    cache_limit: usize,
    tile_pixels: u32,
    // Tile under the pointer and when it got there (drives the title marquee).
    hovered: Option<(usize, Instant)>,
    // The one pending repaint at the end of a marquee pause.
    marquee_wake: title::Wake,
    review_open: bool,
    scroll: VirtualListScrollHandle,
    row_sizes: std::rc::Rc<Vec<Size<Pixels>>>,
    scroll_selection: bool,
    last_columns: usize,
    focus: FocusHandle,
    search_input: Entity<InputState>,
    _search_subscription: Subscription,
    /// The Enter and Space presses under way; see `Gallery::watch_focus`.
    click_presses: Vec<ui::KeyPress>,
    /// The last named key pressed inside the gallery, while it may still
    /// repeat; see `Gallery::watch_focus`.
    held: Option<ui::KeyPress>,
    /// Focus-lost listener and key-down interceptor of `watch_focus`, which
    /// also records key presses in `modality`.
    _focus_watch: [Subscription; 2],
    /// The device of the last key or mouse press; see `ui::Modality`.
    modality: ui::Modality,
    /// The focus at the last mouse press or keyboard opening of a menu or
    /// popover; see `Gallery::opener`. None for a press while a menu or
    /// popover is open.
    press_focus: Option<WeakFocusHandle>,
    /// The open header and inspector menus and popovers; see `ui::popup`.
    popups: ui::popup::Popups,
    /// The opener of the open header or inspector popover; see
    /// `Gallery::popover_toggled`.
    popover_opener: Option<WeakFocusHandle>,
    query: browse::Query,
    facets: browse::Facets,
    scope_counts: browse::ScopeCounts,
    collections: collections::Collections,
    collections_error: Option<String>,
    collections_write_seq: u64,
    safety: Vec<safety::Status>,
    visible: Vec<usize>,
    safe_only: bool,
    safety_task: Option<Task<()>>,
    recheck_tasks: HashMap<String, Task<()>>,
    verification: Verification,
    renderer_compat: Option<renderer::compat::RendererDiagnostic>,
    /// Renderer gaps the inspector explains; none until probed.
    renderer_gaps: renderer::capabilities::RendererGaps,
    renderer_probe_task: Option<Task<()>>,
    renderer_gaps_task: Option<Task<()>>,
    /// Keeps the focused inspector control in view.
    inspector_scroll: ui::focus_scroll::FocusScroll,
    /// Workshop ID of the wallpaper the inspector last showed, so another
    /// one opens at the top.
    inspector_shown_id: Option<String>,
    #[cfg(test)]
    renders: usize,
}
struct Thumbnail {
    preview: Option<preview::PreviewFrame>,
    used: u64,
}
/// Messages from the verification worker to the gallery.
enum Update {
    Item(usize, safety::Status),
    Complete,
    Failed(String),
}
actions!(
    gallery,
    [
        Quit,
        Apply,
        Next,
        Previous,
        Up,
        Down,
        NextOutput,
        FocusSearch,
        FocusGrid,
        FocusProperties,
        ClearOrBlurSearch,
        ToggleFavourite,
        RefreshLibrary,
        BrowseWorkshop,
        OpenWorkshopItem,
        TogglePreviewMotion,
        OpenPlaybackSettings,
        OpenAutomation,
        OpenLocalProjects,
        NextPlaylistWallpaper,
        RestoreShortcutProfile
    ]
);
/// Check every item against the whitelist on a few background threads,
/// reusing cached hashes of unchanged trees. Results are streamed so progress
/// and newly verified tiles appear as they finish.
fn verify_all(
    items: Vec<(String, PathBuf)>,
    sender: futures::channel::mpsc::UnboundedSender<Update>,
) {
    let path = safety::whitelist_path();
    let reviews = match safety::read_whitelist(&path) {
        Ok(reviews) => reviews,
        Err(error) => {
            let _ = sender.unbounded_send(Update::Failed(format!(
                "Could not load whitelist {}: {error:#}",
                path.display()
            )));
            return;
        }
    };
    let roots = library::libraries();
    let cache = safety::HashCache::shared();
    let mut open = true;
    safety::parallel_map(
        &items,
        |(id, directory)| safety::assess_installed(&reviews, id, directory, &roots, Some(cache)),
        |index, status| {
            open = sender.unbounded_send(Update::Item(index, status)).is_ok();
            open
        },
    );
    if open {
        let installed: std::collections::HashSet<&str> =
            items.iter().map(|(id, _)| id.as_str()).collect();
        cache.retain(|id| installed.contains(id));
    }
    if let Err(e) = cache.flush() {
        log::warn!("Cannot save hash cache: {e:#}");
    }
    if open {
        let _ = sender.unbounded_send(Update::Complete);
    }
}
impl Gallery {
    fn new(
        items: Vec<library::Wallpaper>,
        skipped: Vec<library::Skipped>,
        outputs: Vec<backend::Output>,
        initial: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let gallery = Self::new_with_env(
            items,
            skipped,
            outputs,
            initial,
            GalleryEnv::live(),
            window,
            cx,
        );
        gallery.watch_outputs(cx);
        gallery
    }

    fn new_with_env(
        items: Vec<library::Wallpaper>,
        skipped: Vec<library::Skipped>,
        outputs: Vec<backend::Output>,
        initial: Option<usize>,
        env: GalleryEnv,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let assignments = Self::read_assignments_at(&env.assignments_path);
        let prefs = Preferences::read(&env.preferences_path).unwrap_or_else(|e| {
            log::warn!("Cannot read gallery preferences: {e:#}");
            Preferences::default()
        });
        let (collections, collections_error) = match collections::read(&env.collections_path) {
            Ok(store) => (store, None),
            Err(e) => {
                log::warn!("Cannot read collections: {e:#}");
                (collections::Collections::default(), Some(format!("{e:#}")))
            }
        };
        let selected = initial
            .or_else(|| {
                let id = &assignments
                    .active_assignment(outputs.first()?, &outputs)?
                    .wallpaper_id;
                items.iter().position(|i| &i.id == id)
            })
            .unwrap_or(0);
        let count = items.len();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search wallpapers…"));
        let search_subscription = cx.subscribe_in(
            &search_input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    if this.query.text != text {
                        this.query.text = text;
                        this.scroll_selection = true;
                        this.rebuild_visible(cx);
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.focus.focus(window);
                }
                _ => {}
            },
        );
        let property_editor = ui::PropertyEditor::new(&env.properties_path, cx);
        let mut gallery = Self {
            items,
            skipped,
            output: outputs.first().map(backend::Output::key),
            outputs,
            selected,
            display_mode_draft: None,
            assignments,
            property_editor,
            sidebar_width: prefs.sidebar_width,
            prefs,
            env,
            status: String::new(),
            busy: false,
            automation: gallery_automation::Automation::default(),
            pool: preview::Pool::new(),
            thumbnails: HashMap::new(),
            thumbnail_tasks: HashMap::new(),
            requested: HashSet::new(),
            frame: 0,
            large: Vec::new(),
            large_frame: 0,
            generation: 0,
            library_generation: 0,
            refresh_generation: 0,
            refresh_cancel: None,
            refresh_task: None,
            refreshing: false,
            large_task: None,
            animation: None,
            window_active: window.is_window_active(),
            preview_visible: false,
            cache_limit: 256,
            tile_pixels: 0,
            hovered: None,
            marquee_wake: title::Wake::default(),
            review_open: false,
            scroll: VirtualListScrollHandle::new(),
            row_sizes: Default::default(),
            scroll_selection: true,
            last_columns: 0,
            focus: cx.focus_handle(),
            search_input,
            _search_subscription: search_subscription,
            click_presses: Vec::new(),
            held: None,
            _focus_watch: Self::watch_focus(window, cx),
            modality: ui::Modality::default(),
            press_focus: None,
            popups: ui::popup::Popups::default(),
            popover_opener: None,
            query: browse::Query::default(),
            facets: browse::Facets::default(),
            scope_counts: browse::ScopeCounts::default(),
            collections,
            collections_error,
            collections_write_seq: 0,
            safety: vec![safety::Status::unreviewed("Checking reviews…"); count],
            visible: Vec::new(),
            safe_only: true,
            safety_task: None,
            recheck_tasks: HashMap::new(),
            verification: Verification::Checking {
                completed: 0,
                total: count,
            },
            renderer_compat: None,
            renderer_gaps: Default::default(),
            renderer_probe_task: None,
            renderer_gaps_task: None,
            inspector_scroll: ui::focus_scroll::FocusScroll::new("inspector-body"),
            inspector_shown_id: None,
            #[cfg(test)]
            renders: 0,
        };
        gallery.recompute_browse_metadata();
        gallery.probe_renderer_compat(cx);
        cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            // A key released in another window never sends its key-up here.
            this.click_presses.clear();
            this.held = None;
            this.sync_preview_animation(cx);
            if this.window_active {
                this.reload_external_state(cx);
            }
        })
        .detach();
        gallery
    }

    fn read_assignments_at(path: &std::path::Path) -> library::Config {
        library::load_config(path).unwrap_or_else(|e| {
            log::warn!("Cannot read saved display assignments: {e:#}");
            library::Config::default()
        })
    }

    fn reload_external_state(&mut self, cx: &mut Context<Self>) {
        self.property_editor.reload(&self.env.properties_path);
        self.assignments = Self::read_assignments_at(&self.env.assignments_path);
        match collections::read(&self.env.collections_path) {
            Ok(store) => {
                let changed = self.collections != store || self.collections_error.is_some();
                self.collections = store;
                self.collections_error = None;
                self.reconcile_scope();
                if changed {
                    self.rebuild_visible(cx);
                    return;
                }
            }
            Err(e) => {
                let err = format!("{e:#}");
                let changed = self.collections_error.as_deref() != Some(err.as_str());
                self.collections_error = Some(err);
                self.reconcile_scope();
                if changed {
                    self.rebuild_visible(cx);
                    return;
                }
            }
        }
        cx.notify();
    }

    fn set_preference(&mut self, change: impl Fn(&mut Preferences)) {
        change(&mut self.prefs);
        if let Err(e) = Preferences::update(&self.env.preferences_path, change) {
            log::warn!("Cannot save gallery preferences: {e:#}");
        }
    }

    fn sort(&self) -> browse::Sort {
        browse::Sort {
            key: self.prefs.sort_key,
            descending: self.prefs.sort_descending,
        }
    }

    fn target_assignment(&self) -> Option<(&str, &str)> {
        let output = self.selected_output()?;
        let assignment = self.assignments.active_assignment(output, &self.outputs)?;
        Some((output.label(), &assignment.wallpaper_id))
    }

    fn display_mode(&self) -> Option<library::GroupMode> {
        self.display_mode_draft
            .unwrap_or_else(|| self.assignments.group.as_ref().map(|group| group.mode))
    }

    fn selected_output(&self) -> Option<&backend::Output> {
        let key = self.output.as_ref()?;
        self.outputs.iter().find(|output| output.key() == *key)
    }

    fn next_output(&mut self, cx: &mut Context<Self>) {
        if !self.outputs.is_empty() {
            let next = self
                .outputs
                .iter()
                .position(|o| Some(o.key()) == self.output)
                .map_or(0, |index| (index + 1) % self.outputs.len());
            self.output = Some(self.outputs[next].key());
            cx.notify();
        }
    }

    fn watch_outputs(&self, cx: &mut Context<Self>) {
        let background = cx.background_executor().clone();
        cx.spawn(async move |gallery, cx| {
            loop {
                background.timer(Duration::from_secs(1)).await;
                let outputs = background.spawn(async { backend::discover() }).await;
                if gallery
                    .update(cx, |this, cx| {
                        if let Some(outputs) = outputs.filter(|outputs| outputs != &this.outputs) {
                            if this.output.is_none() {
                                this.output = outputs.first().map(backend::Output::key);
                            }
                            if this.status.starts_with("Applied to ") {
                                this.status.clear();
                            }
                            this.outputs = outputs;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn can_apply(&self, index: usize) -> bool {
        self.safety[index].allowed && self.items[index].unsupported.is_none()
    }

    fn allowed_by_safety(&self, index: usize) -> bool {
        !self.safe_only || self.can_apply(index)
    }

    fn selected_visible(&self) -> Option<usize> {
        (self.selected < self.items.len() && self.visible.contains(&self.selected))
            .then_some(self.selected)
    }

    fn probe_renderer_compat(&mut self, cx: &mut Context<Self>) {
        let probe = self.env.renderer_probe.clone();
        let job = cx.background_executor().spawn(async move { probe() });
        // A separate job, so scanning the renderer's files never delays the
        // web startup warning.
        let gaps_probe = self.env.gaps_probe.clone();
        let gaps_job = cx.background_executor().spawn(async move { gaps_probe() });
        self.renderer_gaps_task = Some(cx.spawn(async move |this, cx| {
            let gaps = gaps_job.await;
            _ = this.update(cx, |this, cx| {
                this.renderer_gaps = gaps;
                cx.notify();
            });
        }));
        self.renderer_probe_task = Some(cx.spawn(async move |this, cx| {
            let diagnostic = job.await;
            _ = this.update(cx, |this, cx| {
                this.renderer_compat = Some(diagnostic);
                cx.notify();
            });
        }));
    }

    fn renderer_web_diagnostic(&self) -> Option<&renderer::compat::RendererDiagnostic> {
        self.renderer_compat
            .as_ref()
            .filter(|diag| diag.is_cef_link_order_affected())
    }

    fn has_renderer_web_warning(&self) -> bool {
        self.items
            .iter()
            .any(|item| self.renderer_warning_for(item).is_some())
    }

    fn renderer_warning_for(
        &self,
        item: &library::Wallpaper,
    ) -> Option<&renderer::compat::RendererDiagnostic> {
        (item.kind.eq_ignore_ascii_case("web") && item.unsupported.is_none())
            .then(|| self.renderer_web_diagnostic())
            .flatten()
    }

    fn has_diagnostics(&self) -> bool {
        !self.skipped.is_empty()
            || self.collections_error.is_some()
            || self.has_renderer_web_warning()
    }

    fn reconcile_scope(&mut self) {
        if self.collections_error.is_some() {
            if !matches!(self.query.scope, browse::Scope::All) {
                self.query.scope = browse::Scope::All;
                self.scroll_selection = true;
            }
            return;
        }
        if let browse::Scope::Collection(name) = &self.query.scope
            && !self.collections.collections.contains_key(name)
        {
            self.query.scope = browse::Scope::All;
            self.scroll_selection = true;
        }
    }

    fn recompute_browse_metadata(&mut self) {
        let safe_only = self.safe_only;
        let items = &self.items;
        let safety = &self.safety;
        let allowed =
            |i: usize| !safe_only || (safety[i].allowed && items[i].unsupported.is_none());
        self.scope_counts = browse::scope_counts(items, allowed, &self.collections);
        self.facets = browse::facets(items, allowed, &self.collections, &self.query);
    }

    fn rebuild_visible(&mut self, cx: &mut Context<Self>) {
        let was_shown = self.visible.contains(&self.selected);
        let sort = self.sort();
        self.visible = browse::visible(
            &self.items,
            |i| self.allowed_by_safety(i),
            &self.collections,
            &self.query,
            sort,
        );
        self.recompute_browse_metadata();
        let shown = self.visible.contains(&self.selected);
        if !shown {
            self.large_task.take();
            self.drop_large(cx);
            // While verification runs, the requested selection (saved
            // assignment or --select) may still become visible; only fall
            // back to the first item once every result is in.
            if !matches!(self.verification, Verification::Checking { .. })
                && let Some(index) = self.visible.first().copied()
            {
                self.select(index, cx);
            }
        } else if !was_shown {
            // The requested selection just appeared: load its preview and
            // bring it into view once.
            self.select(self.selected, cx);
        }
        cx.notify();
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |state, cx| {
            state.focus(window, cx);
        });
    }

    fn clear_or_blur_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_input.read(cx).value().is_empty() {
            self.search_input.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
            self.query.text.clear();
            self.scroll_selection = true;
            self.rebuild_visible(cx);
        } else {
            self.focus.focus(window);
        }
    }

    fn set_scope(&mut self, scope: browse::Scope, cx: &mut Context<Self>) {
        if self.query.scope != scope {
            self.query.scope = scope;
            self.scroll_selection = true;
            self.rebuild_visible(cx);
        }
    }

    fn toggle_kind_filter(&mut self, kind: &str, cx: &mut Context<Self>) {
        if !self.query.kinds.remove(kind) {
            self.query.kinds.insert(kind.to_owned());
        }
        self.scroll_selection = true;
        self.rebuild_visible(cx);
    }

    fn toggle_rating_filter(&mut self, rating: browse::ContentRating, cx: &mut Context<Self>) {
        if !self.query.ratings.remove(&rating) {
            self.query.ratings.insert(rating);
        }
        self.scroll_selection = true;
        self.rebuild_visible(cx);
    }

    fn toggle_resolution_filter(&mut self, res: browse::ResolutionClass, cx: &mut Context<Self>) {
        if !self.query.resolutions.remove(&res) {
            self.query.resolutions.insert(res);
        }
        self.scroll_selection = true;
        self.rebuild_visible(cx);
    }

    fn toggle_tag_filter(&mut self, tag: &str, cx: &mut Context<Self>) {
        if !self.query.tags.remove(tag) {
            self.query.tags.insert(tag.to_owned());
        }
        self.scroll_selection = true;
        self.rebuild_visible(cx);
    }

    fn clear_filters(&mut self, cx: &mut Context<Self>) {
        self.query.clear_filters();
        self.scroll_selection = true;
        self.rebuild_visible(cx);
    }

    fn clear_search_and_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.query.clear_search_and_filters();
        self.scroll_selection = true;
        self.rebuild_visible(cx);
    }

    fn set_sort_key(&mut self, key: browse::SortKey, cx: &mut Context<Self>) {
        if self.prefs.sort_key != key {
            self.set_preference(|p| p.sort_key = key);
            self.scroll_selection = true;
            self.rebuild_visible(cx);
        }
    }

    fn toggle_sort_direction(&mut self, cx: &mut Context<Self>) {
        let next = !self.prefs.sort_descending;
        self.set_preference(|p| p.sort_descending = next);
        self.scroll_selection = true;
        self.rebuild_visible(cx);
    }

    fn mutate_collections<R>(
        &mut self,
        report_in_status: bool,
        op: impl FnOnce(&mut collections::Collections) -> std::result::Result<R, String>,
        after_update: impl FnOnce(&mut Self, &R),
        cx: &mut Context<Self>,
    ) -> std::result::Result<R, String> {
        if let Some(err) = &self.collections_error {
            let msg = format!("Collections unavailable: {err}");
            if report_in_status {
                self.status = msg.clone();
                cx.notify();
            }
            return Err(msg);
        }
        match collections::update(&self.env.collections_path, op) {
            Ok((updated, out)) => {
                self.collections_write_seq = self.collections_write_seq.wrapping_add(1);
                self.collections = updated;
                self.collections_error = None;
                after_update(self, &out);
                self.reconcile_scope();
                self.rebuild_visible(cx);
                Ok(out)
            }
            Err(collections::UpdateError::Validation(msg)) => {
                if report_in_status {
                    self.status = msg.clone();
                    cx.notify();
                }
                Err(msg)
            }
            Err(collections::UpdateError::Storage(err)) => {
                let msg = format!("{err:#}");
                self.collections_error = Some(msg.clone());
                self.reconcile_scope();
                if report_in_status {
                    self.status = format!("Cannot save collections: {msg}");
                }
                self.rebuild_visible(cx);
                Err(msg)
            }
        }
    }

    fn toggle_selected_favourite(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.selected_visible() else {
            return;
        };
        let id = self.items[index].id.clone();
        self.toggle_favourite_id(&id, cx);
    }

    fn toggle_favourite_id(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_owned();
        if let Ok(added) = self.mutate_collections(true, |c| c.toggle_favourite(&id), |_, _| {}, cx)
        {
            self.status = if added {
                "Added to favourites".into()
            } else {
                "Removed from favourites".into()
            };
            cx.notify();
        }
    }

    fn create_collection(
        &mut self,
        raw_name: &str,
        initial_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> std::result::Result<(), String> {
        let raw_name = raw_name.to_owned();
        let initial_id = initial_id.map(str::to_owned);
        self.mutate_collections(
            false,
            |c| c.create_collection(&raw_name, initial_id.as_deref()),
            |_, _| {},
            cx,
        )
        .map(|name| {
            self.status = format!("Created collection \"{name}\"");
            cx.notify();
        })
    }

    fn rename_collection(
        &mut self,
        old_name: &str,
        raw_new_name: &str,
        cx: &mut Context<Self>,
    ) -> std::result::Result<(), String> {
        let old = old_name.to_owned();
        let new_raw = raw_new_name.to_owned();
        let renamed = self.mutate_collections(
            false,
            |c| c.rename_collection(&old, &new_raw),
            |this, renamed| {
                if matches!(&this.query.scope, browse::Scope::Collection(cur) if cur == &old) {
                    this.query.scope = browse::Scope::Collection(renamed.clone());
                }
            },
            cx,
        )?;
        self.status = format!("Renamed collection to \"{renamed}\"");
        cx.notify();
        Ok(())
    }

    fn delete_collection(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> std::result::Result<(), String> {
        let target = name.to_owned();
        self.mutate_collections(false, |c| c.delete_collection(&target), |_, _| {}, cx)?;
        self.status = format!("Deleted collection \"{target}\"");
        cx.notify();
        Ok(())
    }

    fn toggle_collection_membership(&mut self, name: &str, id: &str, cx: &mut Context<Self>) {
        let name = name.to_owned();
        let id = id.to_owned();
        let _ = self.mutate_collections(true, |c| c.toggle_membership(&name, &id), |_, _| {}, cx);
    }

    fn refresh_library(&mut self, cx: &mut Context<Self>) {
        if let Some(prev) = self.refresh_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        let refresh_gen = self.refresh_generation;
        let write_seq = self.collections_write_seq;
        let cancel = Arc::new(AtomicBool::new(false));
        self.refresh_cancel = Some(cancel.clone());
        self.refreshing = true;
        cx.notify();

        let scanner = self.env.scanner.clone();
        let collections_path = self.env.collections_path.clone();
        let job = cx.background_executor().spawn(async move {
            let (items, skipped) = scanner(&cancel);
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let collections_result = collections::read(&collections_path);
            Some((items, skipped, collections_result))
        });

        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            let Some((items, skipped, collections_result)) = job.await else {
                return;
            };
            _ = this.update(cx, |this, cx| {
                if this.refresh_generation != refresh_gen {
                    return;
                }
                this.refreshing = false;
                this.refresh_cancel = None;
                this.replace_items(items, skipped, collections_result, write_seq, cx);
            });
        }));
    }

    fn replace_items(
        &mut self,
        items: Vec<library::Wallpaper>,
        skipped: Vec<library::Skipped>,
        collections_result: anyhow::Result<collections::Collections>,
        write_seq_at_start: u64,
        cx: &mut Context<Self>,
    ) {
        let selected_id = self.items.get(self.selected).map(|i| i.id.clone());

        self.library_generation = self.library_generation.wrapping_add(1);
        self.generation = self.generation.wrapping_add(1);
        self.large_task.take();
        self.drop_large(cx);
        self.thumbnail_tasks.clear();
        for (_, thumb) in self.thumbnails.drain() {
            if let Some(frame) = thumb.preview {
                frame.release(cx);
            }
        }
        self.requested.clear();
        self.visible.clear();
        self.hovered = None;
        self.marquee_wake.borrow_mut().take();
        self.recheck_tasks.clear();

        self.items = items;
        self.skipped = skipped;
        self.assignments = Self::read_assignments_at(&self.env.assignments_path);

        let effective_collections = if self.collections_write_seq == write_seq_at_start {
            collections_result
        } else {
            collections::read(&self.env.collections_path)
        };
        match effective_collections {
            Ok(store) => {
                self.collections = store;
                self.collections_error = None;
            }
            Err(e) => {
                self.collections_error = Some(format!("{e:#}"));
            }
        }
        self.reconcile_scope();

        self.selected = selected_id
            .and_then(|id| self.items.iter().position(|i| i.id == id))
            .unwrap_or(0);
        self.scroll_selection = true;
        self.probe_renderer_compat(cx);
        self.refresh_safety(cx);
    }

    fn refresh_safety(&mut self, cx: &mut Context<Self>) {
        self.recheck_tasks.clear();
        self.verification = Verification::Checking {
            completed: 0,
            total: self.items.len(),
        };
        self.safety = vec![safety::Status::unreviewed("Checking reviews…"); self.items.len()];
        self.rebuild_visible(cx);
        let items = self
            .items
            .iter()
            .map(|i| (i.id.clone(), i.directory.clone()))
            .collect();
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        let verifier = self.env.verifier.clone();
        let worker = cx
            .background_executor()
            .spawn(async move { verifier(items, sender) });
        self.listen(receiver, Some(worker), cx);
    }
    /// Apply verification results on the foreground executor. The task is
    /// owned by this entity; each batch updates it through its weak handle
    /// and notifies it, which invalidates the window rendering it.
    fn listen(
        &mut self,
        updates: impl futures::Stream<Item = Update> + Unpin + 'static,
        worker: Option<Task<()>>,
        cx: &mut Context<Self>,
    ) {
        let lib_gen = self.library_generation;
        let mut batches = updates.ready_chunks(256);
        self.safety_task = Some(cx.spawn(async move |this, cx| {
            let _worker = worker;
            while let Some(batch) = batches.next().await {
                let applied = this.update(cx, |this, cx| {
                    if this.library_generation != lib_gen {
                        return false;
                    }
                    for update in batch {
                        this.apply_update(lib_gen, update);
                    }
                    this.rebuild_visible(cx);
                    true
                });
                if !matches!(applied, Ok(true)) {
                    break;
                }
            }
        }));
    }
    fn apply_update(&mut self, lib_gen: u64, update: Update) {
        if self.library_generation != lib_gen {
            return;
        }
        match update {
            Update::Item(index, status) => {
                if let Some(slot) = self.safety.get_mut(index) {
                    *slot = status;
                    if let Verification::Checking { completed, .. } = &mut self.verification {
                        *completed += 1;
                    }
                }
            }
            Update::Complete => {
                self.verification = Verification::Ready;
                // Earlier results inserted tiles above the selection.
                self.scroll_selection = true;
                let safe = self.safety.iter().filter(|s| s.allowed).count();
                let runnable = (0..self.items.len()).filter(|&i| self.can_apply(i)).count();
                eprintln!(
                    "Whitelist verification complete: {safe} of {} wallpapers safe ({runnable} runnable)",
                    self.items.len()
                );
            }
            Update::Failed(error) => {
                eprintln!("{error}");
                self.verification = Verification::Failed(error);
            }
        }
    }
    /// Re-read the whitelist and fully re-hash one item by Workshop ID, bypassing the hash
    /// cache, e.g. after Apply refused it. Results from an older `library_generation` are ignored.
    fn recheck_by_id(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(item) = self.items.iter().find(|i| i.id == id) else {
            return;
        };
        let (id, directory, lib_gen) = (
            item.id.clone(),
            item.directory.clone(),
            self.library_generation,
        );
        let bg_id = id.clone();
        let job = cx.background_executor().spawn(async move {
            // The cached record may be what showed a stale Safe badge; drop it
            // so the next verification pass rehashes this item too.
            let cache = safety::HashCache::shared();
            cache.retain(|cached| cached != bg_id);
            if let Err(e) = cache.flush() {
                log::warn!("Cannot save hash cache: {e:#}");
            }
            match safety::read_whitelist(&safety::whitelist_path()) {
                Ok(reviews) => safety::assess_installed(
                    &reviews,
                    &bg_id,
                    &directory,
                    &library::libraries(),
                    None,
                ),
                Err(e) => safety::Status::unreviewed(format!("Could not load whitelist: {e:#}")),
            }
        });
        let task_id = id.clone();
        let task = cx.spawn(async move |this, cx| {
            let status = job.await;
            _ = this.update(cx, |this, cx| {
                this.recheck_tasks.remove(&task_id);
                if this.library_generation != lib_gen {
                    return;
                }
                if let Some(index) = this.items.iter().position(|i| i.id == task_id) {
                    this.safety[index] = status;
                    this.rebuild_visible(cx);
                }
            });
        });
        self.recheck_tasks.insert(id, task);
    }
    fn move_selection(&mut self, step: grid::Step, cx: &mut Context<Self>) {
        if self.visible.is_empty() {
            return;
        }
        let position = self
            .visible
            .iter()
            .position(|i| *i == self.selected)
            .unwrap_or(0);
        let position = grid::step(position, self.visible.len(), self.last_columns, step);
        self.choose(self.visible[position], cx);
    }
    /// A selection the user made: status sits right above Apply, so feedback
    /// about the previous item would read as if it concerned this one.
    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.busy {
            self.status.clear();
        }
        self.select(index, cx);
    }
    fn drop_large(&mut self, cx: &mut Context<Self>) {
        self.animation.take();
        self.preview_visible = false;
        self.large_frame = 0;
        for frame in self.large.drain(..) {
            frame.release(cx);
        }
    }
    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.large_task.take();
        self.selected = index;
        self.scroll_selection = true;
        self.generation += 1;
        self.drop_large(cx);
        let generation = self.generation;
        if let Some(path) = self.items.get(index).and_then(|i| i.preview.clone())
            && let Some(receiver) = self.pool.request(path, preview::PreviewSize::Inspector)
        {
            self.large_task = Some(cx.spawn(async move |this, cx| {
                if let Ok(result) = receiver.await {
                    _ = this.update(cx, |this, cx| {
                        if this.generation == generation {
                            match result {
                                Ok(frames) => this.set_large_preview(frames, cx),
                                Err(e) => this.status = format!("Preview unavailable: {e}"),
                            }
                            cx.notify();
                        }
                    });
                }
            }));
        }
        cx.notify();
    }
    fn set_large_preview(&mut self, frames: preview::Frames, cx: &mut Context<Self>) {
        self.drop_large(cx);
        self.large = frames;
    }

    fn toggle_preview_motion(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.prefs.animate_preview;
        if let Err(error) = Preferences::update(&self.env.preferences_path, |prefs| {
            prefs.animate_preview = enabled;
        }) {
            self.status = format!("Cannot save preview motion: {error:#}");
        } else {
            self.prefs.animate_preview = enabled;
            self.sync_preview_animation(cx);
        }
        cx.notify();
    }

    /// While visible and active, repaint at the GIF's own frame delays.
    fn sync_preview_animation(&mut self, cx: &mut Context<Self>) {
        if !(self.prefs.animate_preview
            && self.window_active
            && self.preview_visible
            && self.large.len() > 1)
        {
            self.animation.take();
            return;
        }
        if self.animation.is_some() {
            return;
        }
        let delays: Vec<_> = self.large.iter().map(|frame| frame.delay).collect();
        let first = self.large_frame;
        self.animation = Some(cx.spawn(async move |this, cx| {
            for index in (first..delays.len()).chain((0..delays.len()).cycle()) {
                cx.background_executor().timer(delays[index]).await;
                let advanced = this.update(cx, |this, cx| {
                    this.large_frame = (index + 1) % delays.len();
                    log::trace!("Selected preview frame {}", this.large_frame);
                    cx.notify();
                });
                if advanced.is_err() {
                    break;
                }
            }
        }));
    }
    fn thumb(&mut self, index: usize, cx: &mut Context<Self>) -> Option<preview::PreviewFrame> {
        self.requested.insert(index);
        if let Some(thumbnail) = self.thumbnails.get_mut(&index) {
            thumbnail.used = self.frame;
            return thumbnail.preview.clone();
        }
        if !self.thumbnail_tasks.contains_key(&index)
            && let Some(path) = self.items.get(index).and_then(|i| i.preview.clone())
            && let Some(receiver) = self
                .pool
                .request(path, preview::PreviewSize::Tile(self.tile_pixels))
        {
            let lib_gen = self.library_generation;
            let task = cx.spawn(async move |this, cx| {
                if let Ok(result) = receiver.await {
                    _ = this.update(cx, |this, cx| {
                        if this.library_generation != lib_gen {
                            if let Ok(frames) = result {
                                for frame in frames {
                                    frame.release(cx);
                                }
                            }
                            return;
                        }
                        this.thumbnail_tasks.remove(&index);
                        let preview = result.ok().and_then(|frames| frames.into_iter().next());
                        this.thumbnails.insert(
                            index,
                            Thumbnail {
                                preview,
                                used: this.frame,
                            },
                        );
                        this.evict_thumbnails(cx);
                        cx.notify();
                    });
                }
            });
            self.thumbnail_tasks.insert(index, task);
        }
        None
    }
    /// Drop the least recently drawn thumbnails beyond the cache limit.
    fn evict_thumbnails(&mut self, cx: &mut Context<Self>) {
        let excess = self.thumbnails.len().saturating_sub(self.cache_limit);
        if excess == 0 {
            return;
        }
        let mut by_age: Vec<_> = self.thumbnails.iter().map(|(i, t)| (t.used, *i)).collect();
        by_age.select_nth_unstable(excess - 1);
        for (_, index) in by_age.into_iter().take(excess) {
            if let Some(preview) = self.thumbnails.remove(&index).and_then(|t| t.preview) {
                preview.release(cx);
            }
        }
    }
    /// Cancel decodes for tiles the last frame no longer displayed.
    fn cancel_offscreen_thumbnails(&mut self) {
        let requested = std::mem::take(&mut self.requested);
        if !requested.is_empty() {
            self.thumbnail_tasks
                .retain(|index, _| requested.contains(index));
        }
    }
    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.manual_change_busy() {
            return;
        }
        let Some(selected) = self.selected_visible() else {
            return;
        };
        let Some(output) = self.selected_output() else {
            self.status = "Select a connected display.".into();
            cx.notify();
            return;
        };
        if self.display_mode().is_some() && self.outputs.len() < 2 {
            self.status = "Connect at least two displays to clone or span.".into();
            cx.notify();
            return;
        }
        let item = &self.items[selected];
        if let Some(reason) = &item.unsupported {
            self.status = format!("Apply unavailable: {reason}");
            cx.notify();
            return;
        }
        if !self.safety[selected].allowed {
            self.status = format!("Apply refused: {}", self.safety[selected].reason);
            cx.notify();
            return;
        }
        let (output, id) = (output.clone(), item.id.clone());
        let saved_changes = self.property_editor.has_draft(&id);
        let values = match self.property_values_for_apply(selected) {
            Ok(values) => values,
            Err(error) => {
                self.status = format!("{error:#}");
                cx.notify();
                return;
            }
        };
        let group = self.display_mode().map(|mode| (mode, self.outputs.clone()));
        let wallpaper = id.clone();
        self.run_display_change(
            move || backend::Platform.apply(&output, group, &wallpaper, &values),
            Some((id, saved_changes)),
            cx,
        );
    }

    fn restore_display_profile(&mut self, name: String, cx: &mut Context<Self>) {
        let snapshot = self.outputs.clone();
        self.run_display_change(
            move || backend::Platform.restore_profile(&name, &snapshot),
            None,
            cx,
        );
    }

    fn run_display_change(
        &mut self,
        apply: impl FnOnce() -> anyhow::Result<Vec<backend::Output>> + Send + 'static,
        edited: Option<(String, bool)>,
        cx: &mut Context<Self>,
    ) {
        if self.manual_change_busy() {
            return;
        }
        self.stop_automation(cx);
        if self.automation.in_flight {
            self.automation.pending_manual = Some((Box::new(apply), edited));
            self.status = "Stopping automation before manual Apply…".into();
            cx.notify();
            return;
        }
        self.busy = true;
        self.status.clear();
        cx.notify();
        // Platform::apply re-verifies the whitelist and hash itself; the
        // gallery's status is only a hint and never authorizes Apply.
        let job = cx.background_executor().spawn(async move {
            apply()
                .map(|outputs| gallery_automation::display_names(&outputs))
                .map_err(|e| format!("{e:#}"))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.assignments = Self::read_assignments_at(&this.env.assignments_path);
                if result.is_ok() {
                    this.display_mode_draft = None;
                } else if let Some((id, _)) = &edited {
                    this.recheck_by_id(id, cx);
                }
                this.status = match result {
                    Ok(o) => format!("Applied to {o}"),
                    Err(e) if edited.is_some_and(|(_, saved)| saved) => {
                        format!("Properties saved. {e}")
                    }
                    Err(e) => e,
                };
                cx.notify();
            });
        })
        .detach();
    }
}
impl Gallery {
    /// Keep decodes for the rows just outside the viewport, so thumbnails are
    /// usually ready by the time a row scrolls in.
    fn prefetch(&mut self, rows: std::ops::Range<usize>, columns: usize, cx: &mut Context<Self>) {
        let start = rows.start.saturating_sub(1) * columns;
        let end = ((rows.end + 2) * columns).min(self.visible.len());
        for position in start..end {
            self.thumb(self.visible[position], cx);
        }
    }
}
// GPUI and its renderer report swapchain/present problems through `log`.
// WPE_GALLERY_LOG=info|warn|debug prints them to stderr (default: warn).
struct StderrLogger;
impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("[{} {}] {}", record.level(), record.target(), record.args());
        }
    }
    fn flush(&self) {}
}
fn init_logging() {
    let level = std::env::var("WPE_GALLERY_LOG")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(log::LevelFilter::Warn);
    if log::set_logger(&StderrLogger).is_ok() {
        log::set_max_level(level);
    }
}
fn bind_gallery_keys(cx: &mut App) {
    let gallery_context =
        "Gallery && !Input && !Dialog && !Popover && !PopupMenu && !WallpaperProperties";
    let gallery_keys = Some(gallery_context);
    let grid_keys = format!("{gallery_context} && !{}", ui::PANE);
    cx.bind_keys([
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new(
            "ctrl-f",
            FocusSearch,
            Some("Gallery && !Dialog && !Popover && !PopupMenu"),
        ),
        KeyBinding::new(
            "f6",
            FocusProperties,
            Some("Gallery && !Dialog && !PopupMenu"),
        ),
        // Escape on any header or inspector control returns to the grid.
        // The pane's binding excludes Input, so property-row fields keep
        // their own.
        KeyBinding::new(
            "escape",
            FocusGrid,
            Some(&format!(
                "{} && !Input && !Dialog && !Popover && !PopupMenu",
                ui::PANE
            )),
        ),
        KeyBinding::new(
            "escape",
            FocusGrid,
            Some("WallpaperProperties && !PopupMenu"),
        ),
        // Names joined by `&&` must sit on one element (`!` and `>` look along
        // the focus path), and the Input is nested in the section, hence `>`.
        // This outranks Kit's own Enter, so no InputEvent::PressEnter is sent.
        KeyBinding::new("enter", FocusGrid, Some("WallpaperProperties > Input")),
        KeyBinding::new("enter", FocusGrid, Some("SearchInput && !Dialog")),
        KeyBinding::new("escape", ClearOrBlurSearch, Some("SearchInput && !Dialog")),
        KeyBinding::new("ctrl-d", ToggleFavourite, gallery_keys),
        KeyBinding::new("ctrl-r", RefreshLibrary, gallery_keys),
        KeyBinding::new("alt-w", BrowseWorkshop, gallery_keys),
        KeyBinding::new("alt-shift-w", OpenWorkshopItem, gallery_keys),
        KeyBinding::new("ctrl-shift-m", TogglePreviewMotion, gallery_keys),
        KeyBinding::new("ctrl-shift-p", OpenPlaybackSettings, gallery_keys),
        KeyBinding::new("ctrl-shift-l", OpenAutomation, gallery_keys),
        #[cfg(target_os = "linux")]
        KeyBinding::new("ctrl-shift-j", OpenLocalProjects, gallery_keys),
        KeyBinding::new("ctrl-shift-n", NextPlaylistWallpaper, gallery_keys),
        KeyBinding::new("ctrl-shift-o", RestoreShortcutProfile, gallery_keys),
        // Enter and Tab belong to a focused control: they run grid shortcuts
        // only while the grid itself has focus.
        KeyBinding::new("enter", Apply, Some(&grid_keys)),
        KeyBinding::new("right", Next, gallery_keys),
        KeyBinding::new("left", Previous, gallery_keys),
        KeyBinding::new("up", Up, gallery_keys),
        KeyBinding::new("down", Down, gallery_keys),
        KeyBinding::new("tab", NextOutput, Some(&grid_keys)),
    ]);
}
fn main() -> anyhow::Result<()> {
    init_logging();
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--content-hash") {
        let path = args
            .get(2)
            .context("usage: wpe-gallery --content-hash ITEM_DIRECTORY")?;
        println!("{}", safety::content_hash(std::path::Path::new(path))?);
        return Ok(());
    }
    if args.get(1).is_some_and(|a| a == "--launch-renderer") {
        return renderer::launch();
    }
    if args.get(1).is_some_and(|a| a == "--renderer-args") {
        println!("{}", serde_json::to_string(&renderer::arguments()?)?);
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if args.get(1).is_some_and(|a| a == "--audio-status") {
        println!("{}", serde_json::to_string(&renderer::audio::probe())?);
        return Ok(());
    }
    if args.get(1).is_some_and(|a| a == "--renderer-gaps") {
        let gaps = match args.get(2) {
            Some(path) => renderer::capabilities::probe(
                std::path::Path::new(path),
                std::path::Path::new(renderer::capabilities::PACKAGE_DB),
            ),
            None => renderer::capabilities::probe_default(),
        };
        println!("{}", serde_json::to_string_pretty(&gaps)?);
        return Ok(());
    }
    if args.get(1).is_some_and(|a| a == "--diagnose-renderer") {
        let diag = match args.get(2) {
            Some(path) => renderer::compat::diagnose_renderer(std::path::Path::new(path)),
            None => renderer::compat::diagnose_default(),
        };
        println!("{}", serde_json::to_string_pretty(&diag)?);
        return Ok(());
    }
    let (items, warnings) = library::scan();
    let outputs = backend::outputs();
    if args.iter().any(|a| a == "--scan") {
        let warning_strings: Vec<String> = warnings.iter().map(ToString::to_string).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "wallpapers": items,
                "outputs": outputs,
                "warnings": warning_strings,
            }))?
        );
        return Ok(());
    }
    let initial = args
        .windows(2)
        .find(|a| a[0] == "--select")
        .and_then(|a| items.iter().position(|i| i.id == a[1]));
    eprintln!(
        "Loaded {} wallpapers; {} outputs; {} skipped items",
        items.len(),
        outputs.len(),
        warnings.len()
    );
    Application::new()
        .with_assets(gpui_component_assets::Assets)
        .run(move |cx: &mut App| {
            ui::init(cx);
            bind_gallery_keys(cx);
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(1280.), px(840.)),
                        cx,
                    ))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("WPE Gallery".into()),
                        ..Default::default()
                    }),
                    app_id: Some(wpe_gallery::APP_ID.into()),
                    window_min_size: Some(size(px(760.), px(520.))),
                    ..Default::default()
                },
                |window, cx| {
                    let gallery = cx.new(|cx| {
                        let mut gallery =
                            Gallery::new(items, warnings, outputs, initial, window, cx);
                        gallery.focus.focus(window);
                        gallery.refresh_safety(cx);
                        gallery
                    });
                    cx.new(|cx| Root::new(gallery, window, cx))
                },
            )
            .expect("open gallery window");
            cx.activate(true);
        });
    Ok(())
}
#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob export includes a `test` macro that would
    // shadow the built-in attribute `#[gpui::test]` expands to.
    use super::{
        Arc, AtomicBool, Gallery, GalleryEnv, PathBuf, Root, Update, Verification,
        bind_gallery_keys, browse, collections, library, media, properties, renderer, safety, ui,
    };
    use gpui::{AppContext, Entity, TestAppContext, VisualTestContext, WindowHandle};
    use std::{cell::Cell, fs, rc::Rc};

    fn wallpaper(id: &str) -> library::Wallpaper {
        wallpaper_with(id, &format!("Fixture {id}"), "scene", &[], "", None)
    }

    fn wallpaper_with(
        id: &str,
        title: &str,
        kind: &str,
        tags: &[&str],
        description: &str,
        rating: Option<&str>,
    ) -> library::Wallpaper {
        let tags: Vec<String> = tags.iter().map(|s| (*s).into()).collect();
        let resolution = media::Resolution::Fixed {
            width: 1920,
            height: 1080,
        };
        let meta = browse::SearchMeta::build(title, description, kind, &tags, rating, resolution);
        library::Wallpaper {
            id: id.into(),
            directory: PathBuf::from("/fixture").join(id),
            title: title.into(),
            kind: kind.into(),
            unsupported: None,
            tags,
            description: description.into(),
            properties: serde_json::Value::Null,
            audio_reactive: false,
            cursor_events: false,
            cursor_button: false,
            preview: None,
            content_rating: rating.map(String::from),
            resolution,
            size: 1024,
            updated: Some(1_797_000_000),
            added: Some(1_796_000_000),
            steam: None,
            meta,
        }
    }

    fn safe() -> safety::Status {
        safety::Status {
            label: "Safe",
            allowed: true,
            reason: "synthetic".into(),
            review: None,
        }
    }

    fn ok_renderer_diag() -> renderer::compat::RendererDiagnostic {
        renderer::compat::RendererDiagnostic {
            renderer_path: PathBuf::from("/fixture/linux-wallpaperengine"),
            wrapper_script: None,
            resolved_binary: Some(PathBuf::from("/fixture/linux-wallpaperengine")),
            status: renderer::compat::CompatStatus::Ok,
            direct_needed: vec!["libcef.so".into(), "libc.so.6".into()],
            transitive_cef_via: None,
            bundled_libcef: None,
            upstream_issue: None,
            summary: "ok".into(),
            guidance: None,
        }
    }

    fn affected_renderer_diag() -> renderer::compat::RendererDiagnostic {
        renderer::compat::RendererDiagnostic {
            renderer_path: PathBuf::from("/fixture/linux-wallpaperengine"),
            wrapper_script: None,
            resolved_binary: Some(PathBuf::from("/fixture/linux-wallpaperengine")),
            status: renderer::compat::CompatStatus::CefLinkOrderAffected,
            direct_needed: vec!["liblinux-wallpaperengine-lib.so".into(), "libc.so.6".into()],
            transitive_cef_via: Some("liblinux-wallpaperengine-lib.so".into()),
            bundled_libcef: Some(PathBuf::from("/fixture/libcef.so")),
            upstream_issue: Some(renderer::compat::UPSTREAM_ISSUE_URL.into()),
            summary: "Renderer directly links libc before transitive libcef.so.".into(),
            guidance: Some(renderer::compat::safe_guidance_text().into()),
        }
    }

    pub(super) fn test_env(dir: &std::path::Path) -> GalleryEnv {
        GalleryEnv {
            collections_path: dir.join("collections.json"),
            preferences_path: dir.join("preferences.json"),
            properties_path: dir.join("properties.json"),
            playback_path: dir.join("playback.json"),
            assignments_path: dir.join("assignments.json"),
            projects_root: Some(dir.join("data")),
            scanner: Arc::new(|_| (Vec::new(), Vec::new())),
            // Never touch host whitelist.json, Steam libraries, or ~/.cache/wpe-gallery/hashes.v1.
            verifier: Arc::new(|items, sender| {
                for i in 0..items.len() {
                    let _ = sender.unbounded_send(Update::Item(i, safe()));
                }
                let _ = sender.unbounded_send(Update::Complete);
            }),
            renderer_probe: Arc::new(ok_renderer_diag),
            // Never read the host's renderer or package database.
            gaps_probe: Arc::new(renderer::capabilities::RendererGaps::default),
            playback_probe: Arc::new(|| {
                Ok(renderer::playback::Capabilities {
                    fps: true,
                    fullscreen: true,
                    particles: true,
                    mouse: true,
                    parallax: true,
                    volume: true,
                    audio_processing: true,
                    screen_span: true,
                    ignore_app: true,
                    automute: true,
                    hwdec: true,
                })
            }),
            // Never read the host's sound server.
            #[cfg(target_os = "linux")]
            audio_probe: Arc::new(|| renderer::audio::Status::NotRunning),
        }
    }

    pub(super) fn open_gallery(
        cx: &mut TestAppContext,
        items: Vec<library::Wallpaper>,
        skipped: Vec<library::Skipped>,
        initial: Option<usize>,
        env: GalleryEnv,
    ) -> (WindowHandle<Root>, Entity<Gallery>) {
        cx.update(|cx| {
            ui::init(cx);
            bind_gallery_keys(cx);
        });
        let mut handle: Option<Entity<Gallery>> = None;
        let window = cx.add_window(|window, cx| {
            let gallery = cx.new(|cx| {
                let gallery =
                    Gallery::new_with_env(items, skipped, Vec::new(), initial, env, window, cx);
                gallery.focus.focus(window);
                gallery
            });
            handle = Some(gallery.clone());
            Root::new(gallery, window, cx)
        });
        (window, handle.unwrap())
    }

    /// Issue #23: presses Tab (or `key`) `presses` times and checks that each
    /// focused control in the scroll area `area` (also its debug selector) is
    /// fully inside its viewport, and inside any extra bounds `check` returns
    /// for it. Returns the names of the targets reached.
    pub(super) fn tab_through_area(
        view: &mut VisualTestContext,
        key: &str,
        area: &'static str,
        presses: usize,
        mut check: impl FnMut(&str, &mut VisualTestContext) -> Option<gpui::Bounds<gpui::Pixels>>,
    ) -> Vec<gpui::SharedString> {
        use gpui::px;
        let inside = |inner: gpui::Bounds<gpui::Pixels>, outer: gpui::Bounds<gpui::Pixels>| {
            inner.top() >= outer.top() - px(0.5) && inner.bottom() <= outer.bottom() + px(0.5)
        };
        let mut reached = Vec::new();
        for _ in 0..presses {
            view.simulate_keystrokes(key);
            view.run_until_parked();
            let (in_area, focused) = view.update(|window, _| {
                let in_area = window
                    .context_stack()
                    .iter()
                    .any(|context| context.get("focus_area").is_some_and(|name| name == area));
                (in_area, ui::focus_scroll::focused_target(window))
            });
            if !in_area {
                continue;
            }
            let (name, target) =
                focused.expect("a focused control in the scroll area has no target");
            let viewport = view.debug_bounds(area).unwrap();
            assert!(
                inside(target, viewport),
                "{name} {target:?} outside {area} {viewport:?}"
            );
            if let Some(outer) = check(&name, view) {
                assert!(inside(target, outer), "{name} {target:?} outside {outer:?}");
            }
            if !reached.contains(&name) {
                reached.push(name);
            }
        }
        reached
    }

    fn mark_all_safe(
        cx: &mut TestAppContext,
        window: WindowHandle<Root>,
        gallery: &Entity<Gallery>,
        count: usize,
    ) {
        mark_all(cx, window, gallery, count, safe());
    }

    fn mark_all(
        cx: &mut TestAppContext,
        window: WindowHandle<Root>,
        gallery: &Entity<Gallery>,
        count: usize,
        status: safety::Status,
    ) {
        mark(cx, window, gallery, vec![status; count]);
    }

    /// Finishes verification with `statuses[i]` for item `i`.
    fn mark(
        cx: &mut TestAppContext,
        window: WindowHandle<Root>,
        gallery: &Entity<Gallery>,
        statuses: Vec<safety::Status>,
    ) {
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| g.listen(receiver, None, cx));
            })
            .unwrap();
        for (i, status) in statuses.into_iter().enumerate() {
            sender.unbounded_send(Update::Item(i, status)).unwrap();
        }
        sender.unbounded_send(Update::Complete).unwrap();
        cx.run_until_parked();
    }

    /// Presses `key` and releases it: gpui clicks a focused control on
    /// key-up, which keystrokes alone omit.
    fn press(view: &mut VisualTestContext, key: &str) {
        view.simulate_keystrokes(key);
        press_up(view, key);
    }

    /// Releases `key`.
    fn press_up(view: &mut VisualTestContext, key: &str) {
        view.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
        });
        view.run_until_parked();
    }

    /// The focus target holding keyboard focus in the last frame.
    fn focused_name(view: &mut VisualTestContext) -> Option<String> {
        view.update(|window, _| ui::focus_scroll::focused_target(window))
            .map(|(name, _)| name.to_string())
    }

    /// Focuses the grid, then presses Shift+Tab until the focus target
    /// `name` holds focus. Returns its bounds.
    fn shift_tab_to(
        view: &mut VisualTestContext,
        gallery: &Entity<Gallery>,
        name: &str,
    ) -> gpui::Bounds<gpui::Pixels> {
        view.update(|window, cx| gallery.read(cx).focus.focus(window));
        (0..60)
            .find_map(|_| {
                view.simulate_keystrokes("shift-tab");
                view.run_until_parked();
                view.update(|window, _| ui::focus_scroll::focused_target(window))
                    .filter(|(reached, _)| reached == name)
            })
            .unwrap_or_else(|| panic!("{name} never took focus"))
            .1
    }

    fn output_fixture(name: &str) -> super::backend::Output {
        super::backend::Output {
            name: name.into(),
            identity: None,
            make: "Fixture".into(),
            model: name.into(),
            serial: String::new(),
            width: 1920,
            height: 1080,
            lifetime: None,
        }
    }

    /// A gallery for issue #29 with every inspector control drawn: one safe,
    /// reviewed (for Review details), audio-reactive (for Wallpaper
    /// playback) wallpaper, two collections and two displays (so Tab on the
    /// grid has a display to move to). Apply only queues behind a fake
    /// automatic Apply, so `pending_manual` records each Apply without
    /// reaching the backend.
    fn inspector_fixture(
        cx: &mut TestAppContext,
        dir: &std::path::Path,
    ) -> (VisualTestContext, Entity<Gallery>) {
        inspector_fixture_with(cx, dir, Vec::new())
    }

    /// `inspector_fixture` with `more` safe, unreviewed wallpapers after the
    /// first. Refresh finds the same library.
    fn inspector_fixture_with(
        cx: &mut TestAppContext,
        dir: &std::path::Path,
        more: Vec<library::Wallpaper>,
    ) -> (VisualTestContext, Entity<Gallery>) {
        use gpui::{px, size};
        let mut item = wallpaper("1001");
        item.audio_reactive = true;
        let items: Vec<_> = std::iter::once(item).chain(more).collect();
        let mut env = test_env(dir);
        let library = items.clone();
        env.scanner = Arc::new(move |_| (library.clone(), Vec::new()));
        let count = items.len();
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(0), env);
        let reviewed = safety::Status {
            review: Some(safety::Review {
                verdict: safety::Verdict::Safe,
                reviewed: "2026-12-01".into(),
                reviewer: "Fixture".into(),
                notes: String::new(),
                content_hash: "0".repeat(64),
            }),
            ..safe()
        };
        let mut statuses = vec![safe(); count];
        statuses[0] = reviewed;
        mark(cx, window, &gallery, statuses);
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    for name in ["Evening", "Morning"] {
                        g.create_collection(name, None, cx).unwrap();
                    }
                    g.outputs = vec![output_fixture("DP-1"), output_fixture("DP-2")];
                    g.output = Some(g.outputs[0].key());
                    g.automation.in_flight = true;
                });
            })
            .unwrap();
        cx.run_until_parked();
        let view = VisualTestContext::from_window(window.into(), cx);
        // Tall enough that the inspector body shows the favourite and the
        // collections together.
        view.simulate_resize(size(px(1280.), px(900.)));
        view.run_until_parked();
        (view, gallery)
    }

    /// Takes the Apply the fixture queued, if any.
    fn took_apply(view: &mut VisualTestContext, gallery: &Entity<Gallery>) -> bool {
        view.update(|_, cx| gallery.update(cx, |g, _| g.automation.pending_manual.take().is_some()))
    }

    #[gpui::test]
    fn selected_gif_waits_when_its_window_is_inactive(cx: &mut TestAppContext) {
        use std::time::Duration;

        let tmp = tempfile::tempdir().unwrap();
        let (window, gallery) = open_gallery(
            cx,
            vec![wallpaper("1001")],
            Vec::new(),
            Some(0),
            test_env(tmp.path()),
        );
        mark_all_safe(cx, window, &gallery, 1);
        let mut view = VisualTestContext::from_window(window.into(), cx);
        view.deactivate_window();
        let delay = Duration::from_millis(100);
        gallery.update(cx, |gallery, cx| {
            let image = crate::surface::grain();
            let frame = crate::preview::PreviewFrame {
                image: image.clone(),
                reflection: image,
                delay,
            };
            gallery.set_large_preview(vec![frame.clone(), frame], cx);
        });
        cx.run_until_parked();
        cx.executor().advance_clock(delay);
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(gallery.read(cx).large_frame, 0);
            assert!(gallery.read(cx).animation.is_none());
        });
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        gallery.update(cx, |gallery, cx| {
            gallery.preview_visible = true;
            gallery.sync_preview_animation(cx);
        });
        cx.run_until_parked();
        cx.executor().advance_clock(delay);
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(gallery.read(cx).large_frame, 1));

        view.deactivate_window();
        cx.executor().advance_clock(delay);
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(gallery.read(cx).large_frame, 1);
            assert!(gallery.read(cx).animation.is_none());
        });
    }

    #[gpui::test]
    fn property_shortcut_edits_and_validates_without_triggering_apply(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let env = test_env(tmp.path());
        let mut item = wallpaper("1001");
        item.properties = serde_json::json!({
            "tint": {"type": "color", "text": "Tint", "value": "0.0 0.0 0.0"},
        });
        let (window, gallery) = open_gallery(cx, vec![item], Vec::new(), Some(0), env.clone());
        mark_all_safe(cx, window, &gallery, 1);
        let mut view = VisualTestContext::from_window(window.into(), cx);
        view.simulate_keystrokes("f6 ctrl-a i n v a l i d");
        let grid_focused = |view: &mut VisualTestContext| {
            window
                .update(view, |_, window, cx| {
                    gallery.read(cx).focus.is_focused(window)
                })
                .unwrap()
        };
        assert!(!grid_focused(&mut view));
        view.simulate_keystrokes("enter");
        assert!(
            grid_focused(&mut view),
            "Enter in a property field returns to the grid"
        );
        gallery.read_with(&view, |g, _| {
            assert!(!g.busy);
            assert!(g.status.is_empty());
        });
        assert!(
            gallery
                .update(&mut view, |g, _| g.property_values_for_apply(0))
                .is_err()
        );
        assert!(!env.properties_path.exists());

        view.simulate_keystrokes("f6 tab ctrl-a # f f 0 0 0 0 escape");
        let values = gallery
            .update(&mut view, |g, _| g.property_values_for_apply(0))
            .unwrap();
        assert_eq!(values["tint"], "1.0 0.0 0.0");
        assert_eq!(
            properties::read(&env.properties_path).unwrap().get("1001"),
            Some(&values)
        );
        assert!(grid_focused(&mut view));
    }

    // Results produced on another thread while the window is idle must reach
    // the root view as a notify that invalidates the window and re-renders it.
    #[gpui::test]
    fn background_verification_rerenders_root_view(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let items = vec![wallpaper("1"), wallpaper("2"), wallpaper("3")];
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(0), test_env(tmp.path()));
        let notifications = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let notifications = notifications.clone();
            cx.observe(&gallery, move |_, _| {
                notifications.set(notifications.get() + 1)
            })
            .detach()
        });
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |gallery, cx| gallery.listen(receiver, None, cx))
            })
            .unwrap();
        // The selection appears first; later results must still repaint even
        // though they no longer change the selection.
        sender.unbounded_send(Update::Item(0, safe())).unwrap();
        cx.run_until_parked();
        let before = notifications.get();
        let renders = gallery.read_with(cx, |gallery, _| gallery.renders);
        std::thread::spawn(move || {
            sender
                .unbounded_send(Update::Item(1, safety::Status::unreviewed("no review")))
                .unwrap();
            sender.unbounded_send(Update::Item(2, safe())).unwrap();
            sender.unbounded_send(Update::Complete).unwrap();
        })
        .join()
        .unwrap();
        cx.run_until_parked();
        assert!(
            notifications.get() > before,
            "completion did not notify the root view"
        );
        gallery.read_with(cx, |gallery, _| {
            // The test platform draws dirty windows when effects flush.
            assert!(gallery.renders > renders, "window was not invalidated");
            assert_eq!(gallery.verification, Verification::Ready);
            assert_eq!(gallery.visible, vec![0, 2]);
            assert_eq!(gallery.selected, 0);
        });
    }

    #[gpui::test]
    fn missing_selection_falls_back_only_after_verification(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let items = vec![wallpaper("1"), wallpaper("2")];
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(1), test_env(tmp.path()));
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |gallery, cx| gallery.listen(receiver, None, cx))
            })
            .unwrap();
        sender.unbounded_send(Update::Item(0, safe())).unwrap();
        cx.run_until_parked();
        gallery.read_with(cx, |gallery, _| assert_eq!(gallery.selected, 1));
        sender
            .unbounded_send(Update::Item(1, safety::Status::unreviewed("changed")))
            .unwrap();
        sender.unbounded_send(Update::Complete).unwrap();
        cx.run_until_parked();
        gallery.read_with(cx, |gallery, _| assert_eq!(gallery.selected, 0));
    }

    #[gpui::test]
    fn unsupported_safe_item_is_hidden_in_safe_only_and_cannot_apply(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let mut preset = wallpaper("2");
        preset.kind = "preset".into();
        preset.unsupported = Some("Wallpaper Engine presets are not supported.".into());
        let items = vec![wallpaper("1"), preset];
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(1), test_env(tmp.path()));
        mark_all_safe(cx, window, &gallery, 2);
        gallery.read_with(cx, |gallery, _| {
            assert_eq!(gallery.visible, vec![0]);
            assert_eq!(gallery.selected, 0);
            assert!(gallery.can_apply(0));
            assert!(!gallery.can_apply(1));
        });
    }

    #[gpui::test]
    fn search_input_filters_and_hidden_selection_blocks_actions(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let items = vec![
            wallpaper_with(
                "1001",
                "Aurora Sky",
                "scene",
                &["Nature"],
                "Green lights",
                Some("Everyone"),
            ),
            wallpaper_with(
                "2002",
                "Cyber City",
                "video",
                &["Sci-Fi"],
                "Rainy neon",
                Some("Mature"),
            ),
        ];
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(0), test_env(tmp.path()));
        mark_all_safe(cx, window, &gallery, 2);

        // Typing into search Input filters the grid
        window
            .update(cx, |_, window, cx| {
                let search = gallery.read(cx).search_input.clone();
                search.update(cx, |state, cx| state.set_value("cyber", window, cx));
            })
            .unwrap();
        cx.run_until_parked();
        gallery.read_with(cx, |g, _| {
            assert_eq!(g.visible, vec![1]);
            assert_eq!(g.selected, 1);
        });

        // Search with zero matches leaves selected_visible() == None; Ctrl+D / Apply must no-op
        window
            .update(cx, |_, window, cx| {
                let search = gallery.read(cx).search_input.clone();
                search.update(cx, |state, cx| state.set_value("no-such-match", window, cx));
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    assert_eq!(g.visible.len(), 0);
                    assert_eq!(g.selected_visible(), None);
                    g.toggle_selected_favourite(cx);
                    g.apply(cx);
                });
            })
            .unwrap();
        gallery.read_with(cx, |g, _| {
            assert!(g.collections.favourites.is_empty());
            assert!(!g.busy);
        });

        // Two-step Escape: first clears query, second returns focus to gallery
        window
            .update(cx, |_, window, cx| {
                gallery.update(cx, |g, cx| {
                    g.focus_search(window, cx);
                    g.clear_or_blur_search(window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        gallery.read_with(cx, |g, _| {
            assert!(g.query.text.is_empty());
            assert_eq!(g.visible, vec![0, 1]);
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.update(|window, cx| {
            gallery.update(cx, |g, cx| g.clear_or_blur_search(window, cx));
        });
        vcx.update(|window, cx| {
            assert!(gallery.read(cx).focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn favourites_and_collections_persist_survive_refresh_and_reconcile_scope(
        cx: &mut TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let env = test_env(tmp.path());
        let items = vec![
            wallpaper_with("1001", "Aurora", "scene", &["Nature"], "", Some("Everyone")),
            wallpaper_with("1002", "Breeze", "video", &["Calm"], "", Some("Everyone")),
        ];
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(0), env.clone());
        mark_all_safe(cx, window, &gallery, 2);

        // Star 1001 and create collection "Chill" containing 1001
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.toggle_selected_favourite(cx);
                    g.create_collection("Chill", Some("1001"), cx).unwrap();
                    g.set_scope(browse::Scope::Collection("Chill".into()), cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        gallery.read_with(cx, |g, _| {
            assert!(g.collections.is_favourite("1001"));
            assert_eq!(g.visible, vec![0]);
            assert_eq!(g.query.scope, browse::Scope::Collection("Chill".into()));
        });

        // Disk file reflects both
        let on_disk = collections::read(&env.collections_path).unwrap();
        assert!(on_disk.is_favourite("1001"));
        assert!(on_disk.in_collection("Chill", "1001"));

        // Rename updates active scope
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.rename_collection("Chill", "Ambient", cx).unwrap();
                });
            })
            .unwrap();
        gallery.read_with(cx, |g, _| {
            assert_eq!(g.query.scope, browse::Scope::Collection("Ambient".into()));
        });

        // Delete resets active scope to All
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.delete_collection("Ambient", cx).unwrap();
                });
            })
            .unwrap();
        gallery.read_with(cx, |g, _| {
            assert_eq!(g.query.scope, browse::Scope::All);
            assert_eq!(g.visible, vec![0, 1]);
        });
    }

    #[gpui::test]
    fn refresh_while_filtered_carries_selection_by_id_and_ignores_stale_generation(
        cx: &mut TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let env = test_env(tmp.path());
        let initial_items = vec![
            wallpaper_with(
                "1001",
                "Alpha Star",
                "scene",
                &["Space"],
                "",
                Some("Everyone"),
            ),
            wallpaper_with(
                "1002",
                "Beta Star",
                "scene",
                &["Space"],
                "",
                Some("Everyone"),
            ),
        ];
        let (window, gallery) = open_gallery(cx, initial_items, Vec::new(), Some(1), env.clone());

        // Start verification listener on generation 0, keep sender open to send stale updates later
        let (old_tx, old_rx) = futures::channel::mpsc::unbounded();
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.listen(old_rx, None, cx);
                });
            })
            .unwrap();
        old_tx.unbounded_send(Update::Item(0, safe())).unwrap();
        old_tx.unbounded_send(Update::Item(1, safe())).unwrap();
        old_tx.unbounded_send(Update::Complete).unwrap();
        cx.run_until_parked();

        // Filter by "star" and star item 1002
        window
            .update(cx, |_, window, cx| {
                let search = gallery.read(cx).search_input.clone();
                search.update(cx, |state, cx| state.set_value("star", window, cx));
                gallery.update(cx, |g, cx| {
                    g.choose(1, cx);
                    g.toggle_selected_favourite(cx);
                });
            })
            .unwrap();
        cx.run_until_parked();

        // Now simulate a refresh where 1001 was removed, 1003 was added before 1002 (reindexing 1002 -> 0 or 1),
        // and one skipped diagnostic appeared.
        let new_items = vec![
            wallpaper_with(
                "1002",
                "Beta Star",
                "scene",
                &["Space"],
                "",
                Some("Everyone"),
            ),
            wallpaper_with(
                "1003",
                "Gamma Star",
                "scene",
                &["Space"],
                "",
                Some("Everyone"),
            ),
            wallpaper_with("1004", "Other", "video", &[], "", Some("Everyone")),
        ];
        let skipped = vec![library::Skipped {
            path: PathBuf::from("/fixture/bad"),
            reason: "invalid project.json".into(),
        }];
        let on_disk = collections::read(&env.collections_path);
        let write_seq = gallery.read_with(cx, |g, _| g.collections_write_seq);
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.replace_items(new_items, skipped, on_disk, write_seq, cx);
                });
            })
            .unwrap();

        // Old verification sender must NOT corrupt generation 1
        let old_gen = 0;
        let _ = old_tx.unbounded_send(Update::Item(
            0,
            safety::Status::unreviewed("stale from gen 0"),
        ));
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, _| {
                    g.apply_update(
                        old_gen,
                        Update::Item(0, safety::Status::unreviewed("stale direct")),
                    );
                });
            })
            .unwrap();

        // Complete verification for the refreshed library (3 items)
        mark_all_safe(cx, window, &gallery, 3);

        gallery.read_with(cx, |g, _| {
            assert_eq!(g.library_generation, 1);
            // Query "star" remained active; 1002 (index 0) and 1003 (index 1) match, 1004 does not
            assert_eq!(g.query.text, "star");
            assert_eq!(g.visible, vec![0, 1]);
            // Selection carried by Workshop ID "1002" to its new index 0
            assert_eq!(g.selected, 0);
            assert_eq!(g.items[g.selected].id, "1002");
            // Favourite persisted across refresh
            assert!(g.collections.is_favourite("1002"));
            // Skipped diagnostic present
            assert_eq!(g.skipped.len(), 1);
            assert!(g.has_diagnostics());
        });
    }

    #[gpui::test]
    fn unreadable_collections_blocks_writes_and_recovers_after_refresh(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let env = test_env(tmp.path());
        fs::write(&env.collections_path, b"{not valid json").unwrap();

        let items = vec![wallpaper("1001")];
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(0), env.clone());
        mark_all_safe(cx, window, &gallery, 1);

        // Diagnostic surfaced; toggling favourite refuses to overwrite the broken file
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    assert!(g.collections_error.is_some());
                    assert!(g.has_diagnostics());
                    g.toggle_selected_favourite(cx);
                    assert!(g.create_collection("Valid", None, cx).is_err());
                });
            })
            .unwrap();
        assert_eq!(fs::read(&env.collections_path).unwrap(), b"{not valid json");

        // Fix file on disk and refresh -> diagnostic clears and writes work again
        fs::write(
            &env.collections_path,
            br#"{"version":1,"favourites":["1001"],"collections":{}}"#,
        )
        .unwrap();
        let reloaded = collections::read(&env.collections_path);
        let write_seq = gallery.read_with(cx, |g, _| g.collections_write_seq);
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.replace_items(vec![wallpaper("1001")], Vec::new(), reloaded, write_seq, cx);
                });
            })
            .unwrap();
        mark_all_safe(cx, window, &gallery, 1);
        gallery.read_with(cx, |g, _| {
            assert!(g.collections_error.is_none());
            assert!(!g.has_diagnostics());
            assert!(g.collections.is_favourite("1001"));
        });
    }

    #[gpui::test]
    fn concurrent_local_edit_during_refresh_is_not_clobbered(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let env = test_env(tmp.path());
        let items = vec![wallpaper("1001")];
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(0), env.clone());
        mark_all_safe(cx, window, &gallery, 1);

        // Capture pre-edit write_seq and stale empty collections snapshot as if refresh started earlier
        let write_seq_before = gallery.read_with(cx, |g, _| g.collections_write_seq);
        let stale_snapshot = Ok(collections::Collections::default());

        // User stars 1001 while refresh is in flight
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| g.toggle_selected_favourite(cx));
            })
            .unwrap();
        // Refresh finishes with the stale pre-edit snapshot; must re-read disk and keep the star!
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.replace_items(
                        vec![wallpaper("1001")],
                        Vec::new(),
                        stale_snapshot,
                        write_seq_before,
                        cx,
                    );
                });
            })
            .unwrap();
        mark_all_safe(cx, window, &gallery, 1);
        gallery.read_with(cx, |g, _| {
            assert!(g.collections.is_favourite("1001"));
        });
    }

    #[gpui::test]
    fn refresh_with_safe_only_off_clears_stale_selection_and_uses_scanner(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = test_env(tmp.path());
        env.scanner = Arc::new(|cancel: &AtomicBool| {
            assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed));
            (
                vec![wallpaper_with(
                    "2001",
                    "New Arrival",
                    "video",
                    &["Fresh"],
                    "",
                    None,
                )],
                vec![library::Skipped {
                    path: PathBuf::from("/fixture/corrupt"),
                    reason: "missing project.json".into(),
                }],
            )
        });
        let items = vec![wallpaper("1001")];
        let (window, gallery) = open_gallery(cx, items, Vec::new(), Some(0), env);
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.safe_only = false;
                    g.rebuild_visible(cx);
                    g.refresh_library(cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        gallery.read_with(cx, |g, _| {
            assert!(!g.refreshing);
            assert_eq!(g.items.len(), 1);
            assert_eq!(g.items[0].id, "2001");
            assert_eq!(g.skipped.len(), 1);
            assert_eq!(g.visible, vec![0]);
            assert_eq!(g.selected, 0);
        });
    }

    #[gpui::test]
    fn keymap_dispatch_dialog_focus_restoration_and_relaunch_reload(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let env = test_env(tmp.path());
        let items = vec![
            wallpaper_with(
                "1001",
                "Aurora Sky",
                "scene",
                &["Nature"],
                "",
                Some("Everyone"),
            ),
            wallpaper_with(
                "2002",
                "Cyber City",
                "video",
                &["Sci-Fi"],
                "",
                Some("Mature"),
            ),
        ];
        let (window, gallery) = open_gallery(cx, items.clone(), Vec::new(), Some(0), env.clone());
        mark_all_safe(cx, window, &gallery, 2);

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();

        // Ctrl+D via keymap stars the selected wallpaper
        vcx.simulate_keystrokes("ctrl-d");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(gallery.read(cx).collections.is_favourite("1001"));
        });

        // Ctrl+F focuses search; typing filters; Enter returns focus to gallery without applying
        vcx.simulate_keystrokes("ctrl-f");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("c y b e r");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert_eq!(gallery.read(cx).query.text, "cyber");
            assert_eq!(gallery.read(cx).visible, vec![1]);
        });
        press(&mut vcx, "enter");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(gallery.read(cx).focus.is_focused(window));
            assert!(!gallery.read(cx).busy);
        });

        // Focus search again: first Escape clears text, second Escape returns focus to gallery
        vcx.simulate_keystrokes("ctrl-f");
        vcx.run_until_parked();
        press(&mut vcx, "escape");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(gallery.read(cx).query.text.is_empty());
            assert_eq!(gallery.read(cx).visible, vec![0, 1]);
        });
        press(&mut vcx, "escape");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(gallery.read(cx).focus.is_focused(window));
        });

        // The scope menu's New collection… chosen by mouse, here with the
        // search box focused: closing the dialog returns focus to the grid,
        // so the shortcuts work.
        vcx.update(|window, cx| {
            let search = gallery.read(cx).search_input.clone();
            search.update(cx, |s, cx| s.focus(window, cx));
            gallery.update(cx, |g, _| g.modality = ui::Modality::Pointer);
            Gallery::open_from_menu(&gallery.downgrade(), window, cx, |g, window, cx| {
                g.open_new_collection_dialog(None, window, cx);
            });
        });
        vcx.run_until_parked();
        // Type collection name and confirm with Enter
        vcx.simulate_keystrokes("C a l m");
        press(&mut vcx, "enter");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let g = gallery.read(cx);
            assert!(g.collections.collections.contains_key("Calm"));
            assert!(
                g.focus.is_focused(window),
                "focus must return to Gallery after closing collection dialog"
            );
        });
        vcx.update(|_, cx| {
            gallery.update(cx, |g, cx| {
                g.toggle_collection_membership("Calm", "1001", cx)
            });
        });

        // Open Rename dialog and cancel via Escape -> focus still returns to Gallery.focus
        vcx.update(|window, cx| {
            gallery.update(cx, |g, cx| {
                g.open_rename_collection_dialog("Calm".into(), window, cx);
            });
        });
        vcx.run_until_parked();
        press(&mut vcx, "escape");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(
                gallery.read(cx).focus.is_focused(window),
                "focus must return to Gallery after cancelling dialog"
            );
        });

        // Open a fresh Gallery instance against the same collections_path (simulated relaunch)
        let (_window2, gallery2) = open_gallery(cx, items, Vec::new(), Some(0), env);
        gallery2.read_with(cx, |g, _| {
            assert!(g.collections.is_favourite("1001"));
            assert!(g.collections.in_collection("Calm", "1001"));
        });
    }

    #[gpui::test]
    fn workshop_links_follow_the_visible_selection(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (window, gallery) = open_gallery(
            cx,
            vec![wallpaper("1001"), wallpaper("0")],
            Vec::new(),
            Some(0),
            test_env(tmp.path()),
        );
        mark_all_safe(cx, window, &gallery, 2);
        let mut view = VisualTestContext::from_window(window.into(), cx);
        assert!(view.debug_bounds("browse-workshop").is_some());
        assert!(view.debug_bounds("open-workshop-item").is_some());
        assert_eq!(view.opened_url(), None);

        let browse_url = "https://steamcommunity.com/app/431960/workshop/";
        let item_url = "https://steamcommunity.com/sharedfiles/filedetails/?id=1001";
        let steam_url =
            "steam://openurl/https://steamcommunity.com/sharedfiles/filedetails/?id=1001";
        assert!(view.debug_bounds("open-in-steam").is_some());
        let previous_status = gallery.read_with(&view, |gallery, _| gallery.status.clone());
        for url in [steam_url, item_url, browse_url] {
            let previous_url = view.opened_url();
            let reachable = (0..32).any(|_| {
                view.simulate_keystrokes("shift-tab");
                view.update(|window, _| {
                    window
                        .context_stack()
                        .iter()
                        .any(|context| context.contains("WorkshopLink"))
                })
            });
            assert!(
                reachable,
                "Workshop button must be keyboard reachable: {url}"
            );
            assert_eq!(view.opened_url(), previous_url, "focus alone opened a URL");
            view.simulate_keystrokes("enter");
            view.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
            assert_eq!(view.opened_url().as_deref(), Some(url));
            gallery.read_with(&view, |gallery, _| {
                assert_eq!(gallery.status, previous_status)
            });
        }
        view.simulate_keystrokes("escape");
        view.update(|window, cx| assert!(gallery.read(cx).focus.is_focused(window)));
        view.simulate_keystrokes("alt-shift-w");
        assert_eq!(view.opened_url().as_deref(), Some(item_url));
        view.simulate_keystrokes("alt-w");
        assert_eq!(view.opened_url().as_deref(), Some(browse_url));

        // The test platform records only the last URL. Seed an unrelated URL
        // so an accidental handoff to either Workshop page changes that value.
        let sentinel = "about:blank";
        view.update(|_, cx| cx.open_url(sentinel));
        view.update(|_, cx| gallery.update(cx, |gallery, cx| gallery.select(1, cx)));
        gallery.read_with(&view, |gallery, _| {
            assert_eq!(gallery.selected_visible(), Some(1))
        });
        view.simulate_keystrokes("alt-shift-w");
        assert_eq!(view.opened_url().as_deref(), Some(sentinel));

        view.update(|_, cx| gallery.update(cx, |gallery, cx| gallery.select(0, cx)));
        view.simulate_keystrokes("ctrl-f z z z enter");
        view.update(|window, cx| assert!(gallery.read(cx).focus.is_focused(window)));
        gallery.read_with(&view, |gallery, _| {
            assert_eq!(gallery.selected_visible(), None)
        });
        view.simulate_keystrokes("alt-shift-w");
        assert_eq!(view.opened_url().as_deref(), Some(sentinel));
    }

    /// Issue #2: the inspector shows Steam's download state only when the
    /// item's library has a record for it.
    #[gpui::test]
    fn inspector_shows_steam_download_state_only_when_known(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let mut waiting = wallpaper("1001");
        waiting.steam = Some(library::SteamState {
            update_waiting: true,
        });
        let unknown = wallpaper("1002");
        let (window, gallery) = open_gallery(
            cx,
            vec![waiting, unknown],
            Vec::new(),
            Some(0),
            test_env(tmp.path()),
        );
        mark_all_safe(cx, window, &gallery, 2);
        let mut view = VisualTestContext::from_window(window.into(), cx);
        assert!(view.debug_bounds("steam-download-state").is_some());
        assert!(view.debug_bounds("steam-update-hint").is_some());
        view.update(|_, cx| gallery.update(cx, |gallery, cx| gallery.select(1, cx)));
        cx.run_until_parked();
        assert!(view.debug_bounds("steam-download-state").is_none());
        assert!(view.debug_bounds("steam-update-hint").is_none());
    }

    /// Issue #25: keyboard focus inside the inspector body scrolls it into view.
    #[gpui::test]
    fn inspector_keeps_focused_controls_in_view(cx: &mut TestAppContext) {
        use gpui::{px, size};
        let tmp = tempfile::tempdir().unwrap();
        let mut item = wallpaper("1001");
        item.audio_reactive = true;
        item.description = "A long description. ".repeat(20);
        item.properties = serde_json::json!({
            "visible": {"type": "bool", "text": "Visible", "value": true},
            "speed": {"type": "slider", "text": "Speed", "min": 0, "max": 10, "value": 5},
            "mode": {"type": "combo", "text": "Mode", "value": 0,
                     "options": [{"value": 0, "label": "Calm"}, {"value": 1, "label": "Busy"}]},
            "tint": {"type": "color", "text": "Tint", "value": "1 0 0"},
        });
        // A saved override shows the Reset all / Save row.
        let env = test_env(tmp.path());
        properties::save(
            &env.properties_path,
            "1001",
            &item.properties,
            &[("speed".to_owned(), serde_json::json!(7))].into(),
            &Default::default(),
        )
        .unwrap();
        let (window, gallery) = open_gallery(cx, vec![item], Vec::new(), Some(0), env);
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    g.listen(receiver, None, cx);
                    for name in ["Evening", "Morning"] {
                        g.collections
                            .collections
                            .insert(name.into(), Default::default());
                    }
                });
            })
            .unwrap();
        let review = safety::Review {
            verdict: safety::Verdict::Safe,
            reviewed: "2026-12-17".into(),
            reviewer: "Synthetic".into(),
            notes: "Fixture".into(),
            content_hash: "0".repeat(64),
        };
        sender
            .unbounded_send(Update::Item(
                0,
                safety::Status {
                    review: Some(review),
                    ..safe()
                },
            ))
            .unwrap();
        sender.unbounded_send(Update::Complete).unwrap();
        cx.run_until_parked();
        let mut view = VisualTestContext::from_window(window.into(), cx);
        view.simulate_resize(size(px(1080.), px(480.)));
        view.run_until_parked();
        // Far shorter than the preview, fields, collections, properties,
        // description and review, so reaching them all in view needs scrolling.
        let area = view.debug_bounds("inspector-body").unwrap();
        assert!(area.size.height < px(380.), "{area:?}");
        // Backward from the grid into the inspector, around and back again.
        let mut reached =
            tab_through_area(&mut view, "shift-tab", "inspector-body", 60, |_, _| None);
        reached.extend(tab_through_area(
            &mut view,
            "tab",
            "inspector-body",
            60,
            |_, _| None,
        ));
        let mut expected = vec![
            "inspector/favourite",
            "inspector/workshop-links",
            "inspector/collection-Evening",
            "inspector/collection-Morning",
            "inspector/new-collection",
            "inspector/properties",
            "inspector/property-row/visible",
            "inspector/property-row/speed",
            "inspector/property-row/mode",
            "inspector/property-row/tint",
            "inspector/property-actions",
            "inspector/review",
        ];
        if cfg!(target_os = "linux") {
            expected.push("inspector/playback");
        }
        for name in expected {
            assert!(
                reached.iter().any(|r| r == name),
                "{name} never focused: {reached:?}"
            );
        }

        // A click on a row's label, not a control, leaves the scroll alone.
        let row = (0..60)
            .find_map(|_| {
                view.simulate_keystrokes("shift-tab");
                view.run_until_parked();
                view.update(|window, _| ui::focus_scroll::focused_target(window))
                    .filter(|(name, _)| name == "inspector/property-row/speed")
            })
            .expect("the Speed row takes focus")
            .1;
        press(&mut view, "escape");
        view.run_until_parked();
        let before = view.debug_bounds("audio-playback-link").unwrap().top();
        view.simulate_click(
            gpui::point(row.left() + px(6.), row.top() + px(8.)),
            gpui::Modifiers::default(),
        );
        view.run_until_parked();
        let after = view.debug_bounds("audio-playback-link").unwrap().top();
        assert!((after - before).abs() < px(1.), "{before:?} -> {after:?}");

        // F6 shows the first property row again after a wheel scroll moved
        // it away, even though it already has focus.
        let shown = |view: &mut VisualTestContext| {
            let (_, row) = view
                .update(|window, _| ui::focus_scroll::focused_target(window))
                .unwrap();
            let area = view.debug_bounds("inspector-body").unwrap();
            row.top() >= area.top() && row.bottom() <= area.bottom()
        };
        press(&mut view, "f6");
        view.run_until_parked();
        assert!(shown(&mut view));
        view.simulate_event(gpui::ScrollWheelEvent {
            position: area.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-5000.))),
            ..Default::default()
        });
        view.run_until_parked();
        assert!(!shown(&mut view));
        press(&mut view, "f6");
        view.run_until_parked();
        assert!(shown(&mut view), "F6 left the focused row out of view");
    }

    /// Issue #28: Space on a collection checkbox toggles membership and keeps
    /// focus there; a mouse click still hands focus back to the grid.
    #[gpui::test]
    fn collection_checkbox_keeps_focus_after_space(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (window, gallery) = open_gallery(
            cx,
            vec![wallpaper("1001")],
            Vec::new(),
            Some(0),
            test_env(tmp.path()),
        );
        mark_all_safe(cx, window, &gallery, 1);
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| {
                    for name in ["Evening", "Morning"] {
                        g.create_collection(name, None, cx).unwrap();
                    }
                });
            })
            .unwrap();
        cx.run_until_parked();
        let mut view = VisualTestContext::from_window(window.into(), cx);
        let evening = "inspector/collection-Evening";
        let member = |view: &mut VisualTestContext| {
            view.update(|_, cx| {
                gallery.read(cx).collections.collections["Evening"].contains("1001")
            })
        };
        let morning = "inspector/collection-Morning";
        let morning_bounds = shift_tab_to(&mut view, &gallery, morning);
        let evening_bounds = shift_tab_to(&mut view, &gallery, evening);

        press(&mut view, "space");
        assert!(member(&mut view), "Space did not add the item");
        assert_eq!(focused_name(&mut view).as_deref(), Some(evening));
        press(&mut view, "space");
        assert!(!member(&mut view), "a second Space did not remove the item");
        assert_eq!(focused_name(&mut view).as_deref(), Some(evening));

        // A mouse click on Evening while Morning has keyboard focus toggles
        // Evening and returns keyboard focus to the grid. Backward from the
        // grid, Morning comes before Evening. Morning's unmoved bounds mean
        // the inspector is back where it was before focus reached Evening,
        // which sits next to Morning and so did not scroll it; the click lands
        // on Evening.
        assert_eq!(shift_tab_to(&mut view, &gallery, morning), morning_bounds);
        view.simulate_click(evening_bounds.center(), gpui::Modifiers::default());
        view.run_until_parked();
        assert!(member(&mut view), "a click did not add the item");
        let grid = view.update(|window, cx| gallery.read(cx).focus.is_focused(window));
        assert!(grid, "a click left focus off the grid");
    }

    /// Issue #30: another wallpaper opens the inspector at the top, while the
    /// same wallpaper, reselected or reloaded, keeps its scroll position.
    #[gpui::test]
    fn inspector_scrolls_to_top_for_another_wallpaper(cx: &mut TestAppContext) {
        use gpui::{px, size};
        let tmp = tempfile::tempdir().unwrap();
        // Reviews arrive only from the test, so a reload leaves the
        // inspector empty until they do.
        let env = GalleryEnv {
            verifier: Arc::new(|_, _| {}),
            ..test_env(tmp.path())
        };
        let long_wallpaper = |id: &str| library::Wallpaper {
            description: "A long description. ".repeat(60),
            ..wallpaper(id)
        };
        let items = || vec![long_wallpaper("1001"), long_wallpaper("1002")];
        let (window, gallery) = open_gallery(cx, items(), Vec::new(), Some(0), env.clone());
        mark_all_safe(cx, window, &gallery, 2);
        let mut view = VisualTestContext::from_window(window.into(), cx);
        view.simulate_resize(size(px(1080.), px(480.)));
        view.run_until_parked();
        let offset = |view: &mut VisualTestContext| {
            view.update(|_, cx| gallery.read(cx).inspector_scroll.offset())
        };
        let scroll_down = |view: &mut VisualTestContext| {
            let area = view.debug_bounds("inspector-body").unwrap();
            view.simulate_event(gpui::ScrollWheelEvent {
                position: area.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-5000.))),
                ..Default::default()
            });
            view.run_until_parked();
            let scrolled = offset(view);
            assert!(
                scrolled < px(0.),
                "the inspector didn't scroll: {scrolled:?}"
            );
            scrolled
        };

        // Choosing the shown wallpaper again keeps the position.
        let scrolled = scroll_down(&mut view);
        view.update(|_, cx| gallery.update(cx, |g, cx| g.choose(0, cx)));
        view.run_until_parked();
        assert_eq!(offset(&mut view), scrolled);

        // So does a library reload, though the inspector is empty until the
        // reloaded wallpaper's review is checked again.
        let write_seq = gallery.read_with(&view, |g, _| g.collections_write_seq);
        let on_disk = collections::read(&env.collections_path);
        let renders = gallery.read_with(&view, |g, _| g.renders);
        view.update(|_, cx| {
            gallery.update(cx, |g, cx| {
                g.replace_items(items(), Vec::new(), on_disk, write_seq, cx);
            });
        });
        view.run_until_parked();
        gallery.read_with(&view, |g, _| {
            assert_eq!(g.selected_visible(), None);
            assert!(g.renders > renders, "the empty inspector was never drawn");
        });
        mark_all_safe(&mut view, window, &gallery, 2);
        view.run_until_parked();
        gallery.read_with(&view, |g, _| assert_eq!(g.selected_visible(), Some(0)));
        assert_eq!(offset(&mut view), scrolled);

        // The arrow keys open the other wallpaper at the top, both ways.
        view.simulate_keystrokes("right");
        view.run_until_parked();
        gallery.read_with(&view, |g, _| assert_eq!(g.selected, 1));
        assert_eq!(offset(&mut view), px(0.));
        scroll_down(&mut view);
        view.simulate_keystrokes("left");
        view.run_until_parked();
        gallery.read_with(&view, |g, _| assert_eq!(g.selected, 0));
        assert_eq!(offset(&mut view), px(0.));
    }

    /// Issue #29: with any control focused, Enter and Tab belong to the
    /// control. Tab walks every keyboard-reachable control, inspector and
    /// header alike, without changing the display, and at each control
    /// neither Enter nor Tab is bound to a grid shortcut.
    #[gpui::test]
    fn grid_enter_and_tab_stay_off_focused_controls(cx: &mut TestAppContext) {
        use super::{Apply, NextOutput};
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let output =
            |view: &mut VisualTestContext| view.update(|_, cx| gallery.read(cx).output.clone());
        let first = output(&mut view);
        // Grid shortcuts still work with the grid focused.
        press(&mut view, "enter");
        assert!(
            took_apply(&mut view, &gallery),
            "Enter on the grid did not apply"
        );
        press(&mut view, "tab");
        assert_ne!(
            output(&mut view),
            first,
            "Tab on the grid did not change display"
        );
        let second = output(&mut view);

        view.simulate_keystrokes("shift-tab");
        view.run_until_parked();
        // Enter is checked in the keymap: pressing it would click each control,
        // opening dialogs and URLs on the way.
        let keymap = view.update(|_, cx| cx.key_bindings());
        let mut reached = Vec::new();
        let mut header = false;
        let mut previous = None;
        for _ in 0..40 {
            let (focused, stack, grid) = view.update(|window, cx| {
                (
                    window.focused(cx),
                    window.context_stack(),
                    gallery.read(cx).focus.is_focused(window),
                )
            });
            assert!(!grid, "Tab returned focus to the grid");
            assert_ne!(focused, previous, "Tab did not move focus");
            let bound = |key: &str| {
                let keymap = keymap.borrow();
                let keystroke = gpui::Keystroke::parse(key).unwrap();
                keymap
                    .bindings_for_input(&[keystroke], &stack)
                    .0
                    .iter()
                    .map(|binding| binding.action().boxed_clone())
                    .collect::<Vec<_>>()
            };
            let name = stack
                .iter()
                .rev()
                .find_map(|context| context.get("focus_target").cloned());
            assert!(
                !bound("enter").iter().any(|a| a.as_any().is::<Apply>()),
                "Enter runs Apply on {name:?} {stack:?}"
            );
            assert!(
                !bound("tab").iter().any(|a| a.as_any().is::<NextOutput>()),
                "Tab runs NextOutput on {name:?} {stack:?}"
            );
            header |= stack.iter().any(|context| context.contains("SearchInput"));
            if let Some(name) = name.clone()
                && !reached.contains(&name)
            {
                reached.push(name);
            }
            previous = focused;
            view.simulate_keystrokes("tab");
            view.run_until_parked();
            assert_eq!(
                output(&mut view),
                second,
                "Tab changed display from {name:?} {stack:?}"
            );
        }
        assert!(!took_apply(&mut view, &gallery), "Tab applied");
        assert!(header, "Tab never reached the header");
        let mut expected = vec![
            "inspector/favourite",
            "inspector/review",
            "inspector/workshop-links",
            "inspector/collection-Evening",
            "inspector/collection-Morning",
            "inspector/new-collection",
        ];
        if cfg!(target_os = "linux") {
            expected.push("inspector/playback");
        }
        for name in expected {
            assert!(
                reached.iter().any(|r| r == name),
                "Tab skipped {name}: {reached:?}"
            );
        }
    }

    /// Issue #29: Enter and Space click only the focused inspector control and
    /// leave focus on it; Enter on the Apply button applies once through the
    /// button; a mouse click on the favourite button returns focus to the grid.
    #[gpui::test]
    fn enter_and_space_click_only_the_focused_inspector_control(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let favourite = |view: &mut VisualTestContext| {
            view.update(|_, cx| gallery.read(cx).collections.is_favourite("1001"))
        };
        let evening = |view: &mut VisualTestContext| {
            view.update(|_, cx| {
                gallery.read(cx).collections.collections["Evening"].contains("1001")
            })
        };

        let fav = "inspector/favourite";
        let fav_bounds = shift_tab_to(&mut view, &gallery, fav);
        for key in ["enter", "space", "enter"] {
            let was = favourite(&mut view);
            press(&mut view, key);
            assert_ne!(
                favourite(&mut view),
                was,
                "{key} did not toggle the favourite"
            );
            assert!(
                !took_apply(&mut view, &gallery),
                "{key} on the favourite applied"
            );
            assert_eq!(
                focused_name(&mut view).as_deref(),
                Some(fav),
                "{key} moved focus off the favourite"
            );
        }

        // A mouse click on the favourite while it has keyboard focus returns
        // focus to the grid: Kit's button doesn't take focus on mouse-down,
        // so only the click handler moves it. The favourite has kept focus
        // since its bounds were taken, so the inspector has not scrolled.
        let was = favourite(&mut view);
        view.simulate_click(fav_bounds.center(), gpui::Modifiers::default());
        view.run_until_parked();
        assert_ne!(
            favourite(&mut view),
            was,
            "a click did not toggle the favourite"
        );
        let grid = view.update(|window, cx| gallery.read(cx).focus.is_focused(window));
        assert!(grid, "a click left focus off the grid");

        let checkbox = "inspector/collection-Evening";
        shift_tab_to(&mut view, &gallery, checkbox);
        press(&mut view, "enter");
        assert!(evening(&mut view), "Enter did not add the item to Evening");
        assert!(
            !took_apply(&mut view, &gallery),
            "Enter on a checkbox applied"
        );
        assert_eq!(focused_name(&mut view).as_deref(), Some(checkbox));

        // Key-down alone must not apply; the button's key-up click does.
        shift_tab_to(&mut view, &gallery, "inspector/apply");
        view.simulate_keystrokes("enter");
        view.run_until_parked();
        assert!(
            !took_apply(&mut view, &gallery),
            "Enter key-down on Apply ran Apply"
        );
        view.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        view.run_until_parked();
        assert!(
            took_apply(&mut view, &gallery),
            "Enter on the Apply button did not apply"
        );
    }

    /// Whether the grid holds keyboard focus.
    fn grid_focused(view: &mut VisualTestContext, gallery: &Entity<Gallery>) -> bool {
        view.update(|window, cx| gallery.read(cx).focus.is_focused(window))
    }

    /// Issue #31: Escape on a focused header or inspector control, button or
    /// checkbox, returns focus to the grid, where Enter applies again.
    #[gpui::test]
    fn escape_returns_focus_from_controls_to_the_grid(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        for name in [
            "header/sort-direction",
            "inspector/favourite",
            "inspector/collection-Evening",
        ] {
            shift_tab_to(&mut view, &gallery, name);
            press(&mut view, "escape");
            assert!(
                grid_focused(&mut view, &gallery),
                "Escape left focus on {name}"
            );
        }
        press(&mut view, "enter");
        assert!(
            took_apply(&mut view, &gallery),
            "Enter after Escape did not apply"
        );
    }

    /// Issue #31: when the focused control stops being drawn, the grid takes
    /// focus, so the gallery shortcuts keep working. Review details goes away
    /// when Right selects an unreviewed wallpaper, and Apply is disabled
    /// while a change is applying.
    #[gpui::test]
    fn grid_takes_focus_from_a_control_that_disappears(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture_with(cx, tmp.path(), vec![wallpaper("1002")]);
        let selected = |view: &mut VisualTestContext| {
            view.update(|_, cx| {
                let gallery = gallery.read(cx);
                gallery.items[gallery.selected].id.clone()
            })
        };
        view.update(|_, cx| assert_eq!(gallery.read(cx).visible, vec![0, 1]));

        shift_tab_to(&mut view, &gallery, "inspector/review");
        press(&mut view, "right");
        assert_eq!(selected(&mut view), "1002");
        assert!(
            grid_focused(&mut view, &gallery),
            "focus stayed on the vanished Review details"
        );
        press(&mut view, "left");
        assert_eq!(selected(&mut view), "1001", "Left no longer moves");

        shift_tab_to(&mut view, &gallery, "inspector/apply");
        // A manual change under way, with no automatic Apply to queue behind,
        // disables Apply.
        view.update(|_, cx| {
            gallery.update(cx, |g, cx| {
                g.busy = true;
                g.automation.in_flight = false;
                cx.notify();
            });
        });
        view.run_until_parked();
        assert!(
            grid_focused(&mut view, &gallery),
            "focus stayed on the disabled Apply button"
        );
        press(&mut view, "right");
        assert_eq!(selected(&mut view), "1002", "Right no longer moves");
    }

    /// Issue #31: while a dialog is open, a control in it that disappears
    /// leaves focus out of the grid behind the dialog.
    #[gpui::test]
    fn grid_stays_unfocused_behind_a_dialog(cx: &mut TestAppContext) {
        use gpui::{InteractiveElement, ParentElement, div, prelude::FluentBuilder};
        use gpui_component::WindowExt;
        use std::{cell::Cell, rc::Rc};
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let shown = Rc::new(Cell::new(true));
        let control = view.update(|window, cx| {
            let control = cx.focus_handle();
            let (shown, tracked) = (shown.clone(), control.clone());
            window.open_dialog(cx, move |dialog, _, _| {
                dialog.child(
                    div()
                        .when(shown.get(), |d| d.track_focus(&tracked))
                        .child("Control"),
                )
            });
            control
        });
        view.run_until_parked();
        view.update(|window, _| control.focus(window));
        view.run_until_parked();
        shown.set(false);
        view.update(|window, _| window.refresh());
        view.run_until_parked();
        assert!(view.update(|window, cx| window.has_active_dialog(cx)));
        assert!(
            !grid_focused(&mut view, &gallery),
            "the grid took focus behind the dialog"
        );
    }

    /// Issue #31: Space and Enter on the sort direction and Refresh buttons
    /// press them and keep focus there; a mouse click presses them and
    /// returns focus to the grid.
    #[gpui::test]
    fn header_buttons_keep_keyboard_focus(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        type State = fn(&Gallery) -> u64;
        let buttons: [(&str, State); 2] = [
            ("header/sort-direction", |g| {
                u64::from(g.prefs.sort_descending)
            }),
            ("header/refresh", |g| g.refresh_generation),
        ];
        for (name, state) in buttons {
            let read = |view: &mut VisualTestContext| view.update(|_, cx| state(gallery.read(cx)));
            let bounds = shift_tab_to(&mut view, &gallery, name);
            for key in ["space", "enter"] {
                let was = read(&mut view);
                press(&mut view, key);
                assert_ne!(read(&mut view), was, "{key} did not press {name}");
                assert_eq!(
                    focused_name(&mut view).as_deref(),
                    Some(name),
                    "{key} moved focus off {name}"
                );
            }
            assert!(!took_apply(&mut view, &gallery), "a key on {name} applied");
            let was = read(&mut view);
            view.simulate_click(bounds.center(), gpui::Modifiers::default());
            view.run_until_parked();
            assert_ne!(read(&mut view), was, "a click did not press {name}");
            assert!(
                grid_focused(&mut view, &gallery),
                "a click on {name} left focus off the grid"
            );
        }
    }

    /// Issue #31: an Enter released with Shift held ends its press, so the
    /// next Enter clicks; and a Space press overlapped by an Enter still
    /// clicks on its own release.
    #[gpui::test]
    fn click_keys_track_each_press(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let refreshes =
            |view: &mut VisualTestContext| view.update(|_, cx| gallery.read(cx).refresh_generation);
        let descending = |view: &mut VisualTestContext| {
            view.update(|_, cx| gallery.read(cx).prefs.sort_descending)
        };

        shift_tab_to(&mut view, &gallery, "header/sort-direction");
        view.simulate_keystrokes("enter");
        press_up(&mut view, "shift-enter");
        assert!(!descending(&mut view), "a Shift+Enter release clicked");
        shift_tab_to(&mut view, &gallery, "header/refresh");
        let was = refreshes(&mut view);
        press(&mut view, "enter");
        assert_ne!(
            refreshes(&mut view),
            was,
            "Enter after a Shift release did not click"
        );

        let was = refreshes(&mut view);
        view.simulate_keystrokes("space enter");
        press_up(&mut view, "space");
        assert_ne!(
            refreshes(&mut view),
            was,
            "the overlapped Space did not click"
        );
        press_up(&mut view, "enter");
    }

    /// Issue #32 review of #31: a key-up goes only along the focus path, so
    /// with focus on nothing, or on a dialog control that is no longer
    /// drawn, the gallery never sees it. Such a press must not stay
    /// recorded and swallow the next click of its key.
    #[gpui::test]
    fn presses_whose_key_up_misses_the_gallery_end(cx: &mut TestAppContext) {
        use gpui::{InteractiveElement, ParentElement, div, prelude::FluentBuilder};
        use gpui_component::WindowExt;
        use std::{cell::Cell, rc::Rc};
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let refreshes =
            |view: &mut VisualTestContext| view.update(|_, cx| gallery.read(cx).refresh_generation);

        // A dialog control focused, then no longer drawn.
        let shown = Rc::new(Cell::new(true));
        let control = view.update(|window, cx| {
            let control = cx.focus_handle();
            let (shown, tracked) = (shown.clone(), control.clone());
            window.open_dialog(cx, move |dialog, _, _| {
                dialog.child(
                    div()
                        .when(shown.get(), |d| d.track_focus(&tracked))
                        .child("Control"),
                )
            });
            control
        });
        view.run_until_parked();
        view.update(|window, _| control.focus(window));
        view.run_until_parked();
        // Down while the control is drawn, up after it went away.
        view.simulate_keystrokes("space");
        shown.set(false);
        view.update(|window, _| window.refresh());
        view.run_until_parked();
        press_up(&mut view, "space");
        // Down and up with the control gone.
        press(&mut view, "enter");
        view.update(|window, cx| window.close_dialog(cx));
        view.run_until_parked();

        shift_tab_to(&mut view, &gallery, "header/refresh");
        for key in ["space", "enter"] {
            let was = refreshes(&mut view);
            press(&mut view, key);
            assert_ne!(refreshes(&mut view), was, "{key} on Refresh did not click");
        }

        // Nothing focused behind an open dialog.
        view.update(|window, cx| window.open_dialog(cx, |dialog, _, _| dialog.title("Blur")));
        view.run_until_parked();
        view.update(|window, _| window.blur());
        view.run_until_parked();
        press(&mut view, "enter");
        view.update(|window, cx| window.close_dialog(cx));
        view.run_until_parked();
        shift_tab_to(&mut view, &gallery, "header/refresh");
        let was = refreshes(&mut view);
        press(&mut view, "enter");
        assert_ne!(
            refreshes(&mut view),
            was,
            "Enter on Refresh after a blurred press did not click"
        );
    }

    /// Issue #32 review of #31: a press is the element focused at its
    /// key-down, whatever modifiers it began with. Shift+Enter down on
    /// Refresh, Shift up, Enter up clicks Refresh, as gpui does on its own.
    #[gpui::test]
    fn a_press_begun_with_shift_clicks_on_a_plain_release(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let refreshes =
            |view: &mut VisualTestContext| view.update(|_, cx| gallery.read(cx).refresh_generation);
        shift_tab_to(&mut view, &gallery, "header/refresh");
        for key in ["enter", "space"] {
            let was = refreshes(&mut view);
            view.simulate_keystrokes(&format!("shift-{key}"));
            press_up(&mut view, key);
            assert_ne!(
                refreshes(&mut view),
                was,
                "{key} released after Shift did not click"
            );
        }
    }

    /// The focus target holding focus, if focus is outside any open menu or
    /// popover: a trigger's own target also holds its open menu.
    fn focused_outside_popups(view: &mut VisualTestContext) -> Option<String> {
        let in_popup = view.update(|window, _| {
            window
                .context_stack()
                .iter()
                .any(|context| context.contains("PopupMenu") || context.contains("Popover"))
        });
        focused_name(view).filter(|_| !in_popup)
    }

    /// The browsing scope.
    fn scope(view: &mut VisualTestContext, gallery: &Entity<Gallery>) -> browse::Scope {
        view.update(|_, cx| gallery.read(cx).query.scope.clone())
    }

    /// The centre of item `row` of a menu opened under a small `Button`
    /// trigger at `trigger`, with `separators_above` separators before it.
    /// Measured by hovering, with gpui-component 0.5.1: items are 28 px apart
    /// from 24 px below the trigger, and a separator adds 8 px.
    fn menu_row(
        trigger: gpui::Bounds<gpui::Pixels>,
        row: usize,
        separators_above: usize,
    ) -> gpui::Point<gpui::Pixels> {
        use gpui::{point, px};
        let y = 24. + 28. * row as f32 + 8. * separators_above as f32;
        point(
            trigger.origin.x + px(24.),
            trigger.origin.y + trigger.size.height + px(y),
        )
    }

    /// Moves the pointer to `at` and clicks there. Kit menu items take a
    /// click only under a pointer that has moved onto them.
    fn click_at(view: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
        view.simulate_mouse_move(at, None, gpui::Modifiers::default());
        view.simulate_click(at, gpui::Modifiers::default());
        view.run_until_parked();
    }

    /// Issue #32: a scope menu item chosen with Enter, or the menu closed
    /// with Escape, returns focus to the trigger that held it when the menu
    /// opened. That Enter's key-up clicks nothing. A choice by mouse, or a
    /// close by mouse, returns focus to the grid.
    #[gpui::test]
    fn scope_menu_returns_focus_to_its_trigger_after_keys(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let trigger = "header/scope-menu";
        let bounds = shift_tab_to(&mut view, &gallery, trigger);

        view.simulate_click(bounds.center(), Modifiers::default());
        assert_eq!(
            focused_outside_popups(&mut view),
            None,
            "the menu did not open"
        );
        view.simulate_keystrokes("down down");
        press(&mut view, "enter");
        assert_eq!(scope(&mut view, &gallery), browse::Scope::Favourites);
        assert_eq!(focused_outside_popups(&mut view).as_deref(), Some(trigger));
        assert!(!took_apply(&mut view, &gallery), "Enter applied");
        // The trigger's caption, hence its place, follows the scope.
        let bounds = view
            .update(|window, _| ui::focus_scroll::focused_target(window))
            .unwrap()
            .1;

        view.simulate_click(bounds.center(), Modifiers::default());
        press(&mut view, "escape");
        assert_eq!(focused_outside_popups(&mut view).as_deref(), Some(trigger));

        view.simulate_click(bounds.center(), Modifiers::default());
        click_at(&mut view, menu_row(bounds, 0, 0));
        assert_eq!(scope(&mut view, &gallery), browse::Scope::All);
        assert!(
            grid_focused(&mut view, &gallery),
            "a mouse choice left focus off the grid"
        );

        // Closed by mouse without a choice, by a second click on the
        // trigger, the menu also returns focus to the grid.
        let bounds = shift_tab_to(&mut view, &gallery, trigger);
        view.simulate_click(bounds.center(), Modifiers::default());
        assert_eq!(
            focused_outside_popups(&mut view),
            None,
            "the menu did not open"
        );
        click_at(&mut view, bounds.center());
        assert_eq!(scope(&mut view, &gallery), browse::Scope::All);
        assert!(
            grid_focused(&mut view, &gallery),
            "closing the menu by mouse left focus off the grid"
        );
    }

    /// Issue #32: Escape closes the Filters popover back to its trigger;
    /// closing it with the mouse, by clicking the trigger again, returns
    /// focus to the grid.
    #[gpui::test]
    fn filters_popover_returns_focus_to_its_trigger_on_escape(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let trigger = "header/filters";
        let bounds = shift_tab_to(&mut view, &gallery, trigger);

        view.simulate_click(bounds.center(), Modifiers::default());
        assert_eq!(
            focused_outside_popups(&mut view),
            None,
            "Filters did not open"
        );
        press(&mut view, "escape");
        assert_eq!(focused_outside_popups(&mut view).as_deref(), Some(trigger));

        view.simulate_click(bounds.center(), Modifiers::default());
        view.simulate_click(bounds.center(), Modifiers::default());
        view.run_until_parked();
        assert!(
            grid_focused(&mut view, &gallery),
            "closing Filters by mouse left focus off the grid"
        );
    }

    /// Issue #32: a dialog chosen from the scope menu with Enter returns
    /// focus to the menu's trigger when it closes; chosen by mouse, to the
    /// grid.
    #[gpui::test]
    fn scope_menu_dialogs_return_focus_to_the_opener(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        use gpui_component::WindowExt;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let open =
            |view: &mut VisualTestContext| view.update(|window, cx| window.has_active_dialog(cx));
        view.update(|_, cx| {
            gallery.update(cx, |g, cx| {
                g.set_scope(browse::Scope::Collection("Evening".into()), cx)
            })
        });
        let trigger = "header/scope-menu";
        let bounds = shift_tab_to(&mut view, &gallery, trigger);

        // Up from no selection wraps to the last item: Delete, then Rename.
        view.simulate_click(bounds.center(), Modifiers::default());
        view.simulate_keystrokes("up up");
        press(&mut view, "enter");
        assert!(open(&mut view), "Enter did not open Rename collection");
        press(&mut view, "escape");
        assert!(!open(&mut view));
        assert_eq!(focused_outside_popups(&mut view).as_deref(), Some(trigger));

        // All, Favourites, | Evening, Morning, | New, Rename, Delete.
        view.simulate_click(bounds.center(), Modifiers::default());
        click_at(&mut view, menu_row(bounds, 6, 2));
        assert!(open(&mut view), "the click did not open Delete collection");
        press(&mut view, "escape");
        assert!(!open(&mut view));
        assert!(
            grid_focused(&mut view, &gallery),
            "a dialog chosen by mouse closed off the grid"
        );
    }

    /// Issue #32: a dialog opened by Space on a button of the Gallery
    /// settings popover closes back to the gear that opened the popover.
    #[gpui::test]
    fn settings_dialogs_opened_by_keys_close_back_to_the_gear(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        use gpui_component::WindowExt;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let open =
            |view: &mut VisualTestContext| view.update(|window, cx| window.has_active_dialog(cx));
        let gear = "inspector/settings";
        let bounds = shift_tab_to(&mut view, &gallery, gear);
        view.simulate_click(bounds.center(), Modifiers::default());
        assert_eq!(
            focused_outside_popups(&mut view),
            None,
            "settings did not open"
        );
        // Tab through the popover to its first button that opens a dialog
        // (Local projects… on Linux), pressing each on the way.
        let opened = (0..12).any(|_| {
            press(&mut view, "tab");
            press(&mut view, "space");
            open(&mut view)
        });
        assert!(opened, "no settings button opened a dialog");
        press(&mut view, "escape");
        assert!(!open(&mut view));
        assert_eq!(focused_outside_popups(&mut view).as_deref(), Some(gear));
    }

    /// Whether keyboard focus is inside an open popup whose key context
    /// contains `popup` (`"PopupMenu"` or `"Popover"`). A menu sits in a
    /// popover too.
    fn focus_in(view: &mut VisualTestContext, popup: &str) -> bool {
        view.update(|window, _| {
            window
                .context_stack()
                .iter()
                .any(|context| context.contains(popup))
        })
    }

    /// Issue #33: Enter, Space or Down on a focused menu trigger opens its
    /// menu with the first item selected, so a second Enter chooses that
    /// item, and focus returns to the trigger. That Enter's key-up does not
    /// open the menu again, and Down does not move the grid selection.
    #[gpui::test]
    fn menu_triggers_open_from_the_keyboard(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        // Rows of wallpapers, so Down on the grid would move the selection.
        let more = (2..=12).map(|n| wallpaper(&format!("10{n:02}"))).collect();
        let (mut view, gallery) = inspector_fixture_with(cx, tmp.path(), more);
        let selected =
            |view: &mut VisualTestContext| view.update(|_, cx| gallery.read(cx).selected);
        view.update(|window, cx| gallery.read(cx).focus.focus(window));
        view.simulate_keystrokes("down");
        view.run_until_parked();
        assert_ne!(
            selected(&mut view),
            0,
            "Down on the grid kept the selection"
        );
        view.simulate_keystrokes("up");
        view.run_until_parked();
        assert_eq!(selected(&mut view), 0);
        let state = |view: &mut VisualTestContext| {
            view.update(|_, cx| {
                let g = gallery.read(cx);
                (
                    g.query.scope.clone(),
                    g.prefs.sort_key,
                    g.output.as_ref().map(|key| key.label().to_owned()),
                )
            })
        };
        for key in ["enter", "space", "down"] {
            // Each trigger's first item differs from the state it shows.
            view.update(|_, cx| {
                gallery.update(cx, |g, cx| {
                    g.set_scope(browse::Scope::Favourites, cx);
                    g.set_sort_key(browse::SortKey::Size, cx);
                    g.output = Some(g.outputs[1].key());
                })
            });
            view.run_until_parked();
            for trigger in ["header/scope-menu", "header/sort-menu", "inspector/display"] {
                shift_tab_to(&mut view, &gallery, trigger);
                if key == "down" {
                    view.simulate_keystrokes(key);
                    view.run_until_parked();
                } else {
                    press(&mut view, key);
                }
                assert!(
                    focus_in(&mut view, "PopupMenu"),
                    "{key} did not open {trigger}"
                );
                assert_eq!(selected(&mut view), 0, "{key} moved the selection");
                press(&mut view, "enter");
                assert_eq!(
                    focused_outside_popups(&mut view).as_deref(),
                    Some(trigger),
                    "choosing from {trigger}, opened by {key}, left its trigger"
                );
                assert!(!took_apply(&mut view, &gallery), "Enter applied");
            }
            let first_output = view.update(|_, cx| gallery.read(cx).outputs[0].key());
            assert_eq!(
                state(&mut view),
                (
                    browse::Scope::All,
                    browse::SortKey::Title,
                    Some(first_output.label().to_owned()),
                ),
                "{key} opened a menu without its first item selected"
            );
        }
    }

    /// Issue #33: Enter or Space on a focused popover trigger opens the
    /// popover with focus inside it. Escape closes it back to the trigger;
    /// a mouse click on the trigger closes it and returns focus to the grid.
    /// Opened by mouse, Diagnostics and the sort menu stay open when the
    /// gallery draws again.
    #[gpui::test]
    fn popover_triggers_open_from_the_keyboard(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        // A skipped folder shows the Diagnostics trigger.
        view.update(|_, cx| {
            gallery.update(cx, |g, cx| {
                g.skipped = vec![library::Skipped {
                    path: tmp.path().join("broken"),
                    reason: "no project.json".into(),
                }];
                cx.notify();
            })
        });
        view.run_until_parked();
        for key in ["enter", "space"] {
            for trigger in ["header/filters", "header/diagnostics", "inspector/settings"] {
                shift_tab_to(&mut view, &gallery, trigger);
                press(&mut view, key);
                assert!(
                    focus_in(&mut view, "Popover"),
                    "{key} did not open {trigger}"
                );
                press(&mut view, "escape");
                assert_eq!(
                    focused_outside_popups(&mut view).as_deref(),
                    Some(trigger),
                    "Escape closed {trigger}, opened by {key}, off its trigger"
                );
            }
        }
        // Opened by mouse, a popover and a menu stay open when the gallery
        // draws again.
        for (trigger, popup) in [
            ("header/diagnostics", "Popover"),
            ("header/sort-menu", "PopupMenu"),
        ] {
            let bounds = shift_tab_to(&mut view, &gallery, trigger);
            view.simulate_click(bounds.center(), Modifiers::default());
            view.run_until_parked();
            view.update(|_, cx| gallery.update(cx, |_, cx| cx.notify()));
            view.run_until_parked();
            assert!(focus_in(&mut view, popup), "{trigger} closed on a redraw");
            press(&mut view, "escape");
            assert_eq!(focused_outside_popups(&mut view).as_deref(), Some(trigger));
        }

        let bounds = shift_tab_to(&mut view, &gallery, "header/filters");
        press(&mut view, "enter");
        assert!(focus_in(&mut view, "Popover"), "Enter did not open Filters");
        view.simulate_click(bounds.center(), Modifiers::default());
        view.run_until_parked();
        assert!(
            !focus_in(&mut view, "Popover"),
            "the click left Filters open"
        );
        assert!(
            grid_focused(&mut view, &gallery),
            "closing Filters by mouse left focus off the grid"
        );
    }

    /// Issue #33: Diagnostics, open while its trigger goes away, as when a
    /// refresh finds no problems, comes back closed: a click opens it.
    #[gpui::test]
    fn diagnostics_hidden_while_open_come_back_closed(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let skipped = vec![library::Skipped {
            path: tmp.path().join("broken"),
            reason: "no project.json".into(),
        }];
        let set_skipped = |view: &mut VisualTestContext, skipped: Vec<library::Skipped>| {
            view.update(|_, cx| {
                gallery.update(cx, |g, cx| {
                    g.skipped = skipped;
                    cx.notify();
                })
            });
            view.run_until_parked();
        };
        set_skipped(&mut view, skipped.clone());
        shift_tab_to(&mut view, &gallery, "header/diagnostics");
        press(&mut view, "enter");
        assert!(
            focus_in(&mut view, "Popover"),
            "Enter did not open Diagnostics"
        );
        set_skipped(&mut view, Vec::new());
        set_skipped(&mut view, skipped);
        let bounds = shift_tab_to(&mut view, &gallery, "header/diagnostics");
        view.simulate_click(bounds.center(), Modifiers::default());
        view.run_until_parked();
        assert!(
            focus_in(&mut view, "Popover"),
            "Diagnostics came back open, so the click closed them"
        );
    }

    /// Issues #33 and #35: a popover opened by keyboard keeps focus through
    /// a window resize, also with focus on a control inside, so Escape
    /// still closes it and returns focus to its trigger.
    #[gpui::test]
    fn a_popover_keeps_focus_across_a_resize(cx: &mut TestAppContext) {
        use gpui::{px, size};
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        for (width, tabs) in [(1300., 0), (1320., 1)] {
            shift_tab_to(&mut view, &gallery, "header/filters");
            press(&mut view, "enter");
            assert!(focus_in(&mut view, "Popover"), "Enter did not open Filters");
            for _ in 0..tabs {
                press(&mut view, "tab");
            }
            let before = view.update(|window, cx| window.focused(cx));
            view.simulate_resize(size(px(width), px(900.)));
            view.run_until_parked();
            assert!(
                focus_in(&mut view, "Popover"),
                "the resize took focus from Filters after {tabs} Tab"
            );
            assert_eq!(
                view.update(|window, cx| window.focused(cx)),
                before,
                "the resize moved focus within Filters after {tabs} Tab"
            );
            press(&mut view, "escape");
            assert_eq!(
                focused_outside_popups(&mut view).as_deref(),
                Some("header/filters"),
                "Escape after the resize did not close Filters onto its trigger after {tabs} Tab"
            );
        }
    }

    /// Issue #35: a focused header or inspector control keeps keyboard
    /// focus when the window resizes.
    #[gpui::test]
    fn controls_keep_focus_across_a_resize(cx: &mut TestAppContext) {
        use gpui::{px, size};
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        for (target, width) in [
            ("header/filters", 1300.),
            ("header/refresh", 1180.),
            ("inspector/favourite", 1320.),
            ("inspector/apply", 1240.),
        ] {
            shift_tab_to(&mut view, &gallery, target);
            // Each width differs from the last, so every step resizes.
            view.simulate_resize(size(px(width), px(900.)));
            view.run_until_parked();
            assert_eq!(
                focused_name(&mut view).as_deref(),
                Some(target),
                "the resize to {width} took focus from {target}"
            );
        }
    }

    /// Issue #35: a window resize keeps the inspector at its saved width.
    /// The split lays its panels out afresh for each window width instead
    /// of scaling them with the window as the kit does.
    #[gpui::test]
    fn a_window_resize_keeps_the_inspector_at_its_saved_width(cx: &mut TestAppContext) {
        use gpui::{px, size};
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let saved = view.update(|_, cx| gallery.read(cx).prefs.sidebar_width);
        for width in [1600., 1000.] {
            view.simulate_resize(size(px(width), px(900.)));
            view.run_until_parked();
            let drawn = view.update(|_, cx| gallery.read(cx).sidebar_width);
            assert!(
                (drawn - saved).abs() < 1.,
                "the inspector is {drawn} wide at {width}, not its saved {saved}"
            );
        }
    }

    /// Issue #32: a mouse press on the Filters trigger while the scope menu
    /// is open closes the menu and opens Filters, which keeps focus, so
    /// Escape closes it.
    #[gpui::test]
    fn a_popover_opened_as_a_menu_closes_keeps_focus(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let in_popover = |view: &mut VisualTestContext| {
            focus_in(view, "Popover") && !focus_in(view, "PopupMenu")
        };
        let scope = shift_tab_to(&mut view, &gallery, "header/scope-menu");
        let filters = shift_tab_to(&mut view, &gallery, "header/filters");
        view.simulate_click(scope.center(), Modifiers::default());
        view.run_until_parked();
        assert_eq!(
            focused_outside_popups(&mut view),
            None,
            "the scope menu did not open"
        );
        view.simulate_click(filters.center(), Modifiers::default());
        view.run_until_parked();
        assert!(in_popover(&mut view), "Filters did not take focus");
        press(&mut view, "escape");
        assert!(!in_popover(&mut view), "Escape did not close Filters");
    }

    /// Issue #33: a menu opened by mouse while a popover holds focus does
    /// not take the popover's focus, about to vanish, as its opener: the
    /// opener is the grid.
    #[gpui::test]
    fn a_menu_opened_from_a_popover_does_not_return_into_it(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let scope = shift_tab_to(&mut view, &gallery, "header/scope-menu");
        let filters = shift_tab_to(&mut view, &gallery, "header/filters");
        view.simulate_click(filters.center(), Modifiers::default());
        view.run_until_parked();
        assert!(focus_in(&mut view, "Popover"), "Filters did not open");
        view.simulate_click(scope.center(), Modifiers::default());
        view.run_until_parked();
        assert!(
            focus_in(&mut view, "PopupMenu"),
            "the scope menu did not open"
        );
        let opener = view.update(|_, cx| {
            let g = gallery.read(cx);
            g.press_focus
                .as_ref()
                .and_then(gpui::WeakFocusHandle::upgrade)
        });
        assert_eq!(
            opener, None,
            "the menu took the closing popover's focus as its opener"
        );
    }

    /// Issue #31: the New collection dialog, opened from the keyboard,
    /// returns focus to New collection… when it closes, by Escape or by
    /// Enter in its name field. That Enter's key-up must not click the
    /// button again. Opened by a mouse click, it returns focus to the grid.
    #[gpui::test]
    fn new_collection_dialog_returns_focus_to_its_button(cx: &mut TestAppContext) {
        use gpui_component::WindowExt;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let button = "inspector/new-collection";
        let open =
            |view: &mut VisualTestContext| view.update(|window, cx| window.has_active_dialog(cx));

        shift_tab_to(&mut view, &gallery, button);
        press(&mut view, "space");
        assert!(open(&mut view), "Space did not open the dialog");
        press(&mut view, "escape");
        assert!(!open(&mut view), "Escape did not close the dialog");
        assert_eq!(focused_name(&mut view).as_deref(), Some(button));

        press(&mut view, "enter");
        assert!(open(&mut view), "Enter did not open the dialog");
        view.simulate_keystrokes("N i g h t");
        press(&mut view, "enter");
        view.update(|_, cx| {
            assert!(gallery.read(cx).collections.in_collection("Night", "1001"));
        });
        assert!(!open(&mut view), "Enter on Create left a dialog open");
        assert_eq!(focused_name(&mut view).as_deref(), Some(button));

        // Held long enough to repeat, the Enter is still one press that
        // began in the name field.
        press(&mut view, "enter");
        view.simulate_keystrokes("D a w n enter");
        view.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: true,
        });
        press_up(&mut view, "enter");
        view.update(|_, cx| {
            assert!(gallery.read(cx).collections.in_collection("Dawn", "1001"));
        });
        assert!(
            !open(&mut view),
            "a held Enter on Create reopened the dialog"
        );
        assert_eq!(focused_name(&mut view).as_deref(), Some(button));

        // The new checkbox may have moved the button: take its bounds now.
        let bounds = view
            .update(|window, _| ui::focus_scroll::focused_target(window))
            .unwrap()
            .1;
        view.simulate_click(bounds.center(), gpui::Modifiers::default());
        view.run_until_parked();
        assert!(open(&mut view), "a click did not open the dialog");
        press(&mut view, "escape");
        assert!(
            grid_focused(&mut view, &gallery),
            "the dialog opened by a click returned focus off the grid"
        );
    }

    /// Sends a key repeat of `key` as X11 does while it is held: a key-down
    /// without a key-up before it, not marked held.
    fn repeat(view: &mut VisualTestContext, key: &str) {
        view.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: false,
        });
        view.run_until_parked();
    }

    /// Issue #34: Escape held while it closes the Filters popover repeats on
    /// its trigger, where Escape runs `FocusGrid`. The repeats belong to the
    /// press that closed the popover and must not move focus on to the grid.
    #[gpui::test]
    fn held_escape_stays_on_the_trigger_after_a_popover_closes(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let trigger = "header/filters";
        let bounds = shift_tab_to(&mut view, &gallery, trigger);

        view.simulate_click(bounds.center(), Modifiers::default());
        assert_eq!(
            focused_outside_popups(&mut view),
            None,
            "Filters did not open"
        );
        view.simulate_keystrokes("escape");
        assert_eq!(focused_outside_popups(&mut view).as_deref(), Some(trigger));
        repeat(&mut view, "escape");
        repeat(&mut view, "escape");
        assert_eq!(
            focused_outside_popups(&mut view).as_deref(),
            Some(trigger),
            "a held Escape moved focus on to the grid"
        );
        press_up(&mut view, "escape");

        // A fresh press still runs Escape on the trigger.
        press(&mut view, "escape");
        assert!(
            grid_focused(&mut view, &gallery),
            "a new Escape on the trigger left focus off the grid"
        );
    }

    /// Issue #34: Enter held while it chooses a scope menu item opened from
    /// the grid repeats on the grid, where Enter applies. The repeats belong
    /// to the press that chose the item and must not apply.
    #[gpui::test]
    fn held_enter_does_not_apply_after_a_menu_choice(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let trigger = "header/scope-menu";
        let bounds = shift_tab_to(&mut view, &gallery, trigger);

        // Clicked with the grid focused, the menu's opener is the grid.
        view.update(|window, cx| gallery.read(cx).focus.focus(window));
        view.run_until_parked();
        view.simulate_click(bounds.center(), Modifiers::default());
        assert_eq!(
            focused_outside_popups(&mut view),
            None,
            "the menu did not open"
        );
        // All, which keeps the selected wallpaper in view for Apply.
        view.simulate_keystrokes("down enter");
        assert_eq!(scope(&mut view, &gallery), browse::Scope::All);
        assert!(
            grid_focused(&mut view, &gallery),
            "the menu did not return focus to the grid that opened it"
        );
        assert!(!took_apply(&mut view, &gallery), "the choice applied");
        repeat(&mut view, "enter");
        repeat(&mut view, "enter");
        press_up(&mut view, "enter");
        assert!(!took_apply(&mut view, &gallery), "a held Enter applied");

        // A fresh Enter on the grid still applies.
        press(&mut view, "enter");
        assert!(took_apply(&mut view, &gallery), "a new Enter did not apply");
    }

    /// Issue #34: repeats whose focus hasn't moved still act. A held Right
    /// walks the grid; a held Shift+Tab moves on through the controls.
    #[gpui::test]
    fn held_keys_repeat_while_focus_stays(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let more = vec![wallpaper("1002"), wallpaper("1003")];
        let (mut view, gallery) = inspector_fixture_with(cx, tmp.path(), more);
        let selected = |view: &mut VisualTestContext| {
            view.update(|_, cx| {
                let gallery = gallery.read(cx);
                gallery.items[gallery.selected].id.clone()
            })
        };
        view.update(|window, cx| gallery.read(cx).focus.focus(window));
        view.simulate_keystrokes("right");
        repeat(&mut view, "right");
        press_up(&mut view, "right");
        assert_eq!(selected(&mut view), "1003", "a held Right stopped");

        view.simulate_keystrokes("shift-tab");
        let first = focused_name(&mut view);
        assert!(first.is_some(), "Shift+Tab left the grid for nothing");
        repeat(&mut view, "shift-tab");
        assert_ne!(focused_name(&mut view), first, "a held Shift+Tab stopped");
        press_up(&mut view, "shift-tab");
    }

    /// Issue #34: a press ends with the next key pressed, and when the window
    /// loses activation, even if its key-up never came. Its key then acts
    /// again wherever focus went.
    #[gpui::test]
    fn presses_without_a_key_up_end_with_another_key_or_deactivation(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());

        // Escape down on a control, never up, then Shift+Tab to another.
        shift_tab_to(&mut view, &gallery, "header/sort-direction");
        view.simulate_keystrokes("escape");
        assert!(grid_focused(&mut view, &gallery));
        shift_tab_to(&mut view, &gallery, "header/refresh");
        view.simulate_keystrokes("escape");
        assert!(
            grid_focused(&mut view, &gallery),
            "Escape after another key did nothing"
        );

        // Enter down on Refresh, never up, then the window loses activation
        // and focus moves to the grid without a key.
        shift_tab_to(&mut view, &gallery, "header/refresh");
        view.simulate_keystrokes("enter");
        view.deactivate_window();
        view.update(|window, cx| {
            window.activate_window();
            gallery.read(cx).focus.focus(window);
        });
        view.run_until_parked();
        assert!(!took_apply(&mut view, &gallery));
        view.simulate_keystrokes("enter");
        assert!(
            took_apply(&mut view, &gallery),
            "Enter after a deactivation did not apply"
        );
        press_up(&mut view, "enter");
    }

    /// Issue #34: when the focused control goes away, the grid takes focus
    /// and a held key's repeats stop there; its key-up still ends the press.
    /// Behind a dialog, focus stays on nothing and the press ends at once.
    #[gpui::test]
    fn held_keys_stop_after_focus_loss_unless_behind_a_dialog(cx: &mut TestAppContext) {
        use gpui_component::WindowExt;
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());

        // Enter held on Refresh as focus leaves the gallery for the grid.
        shift_tab_to(&mut view, &gallery, "header/refresh");
        view.simulate_keystrokes("enter");
        view.update(|window, _| window.blur());
        view.run_until_parked();
        assert!(grid_focused(&mut view, &gallery));
        repeat(&mut view, "enter");
        assert!(
            !took_apply(&mut view, &gallery),
            "a held Enter applied on the grid after focus loss"
        );
        press_up(&mut view, "enter");
        press(&mut view, "enter");
        assert!(took_apply(&mut view, &gallery), "a new Enter did not apply");

        // Enter down in a dialog, never up, then focus is lost behind it.
        view.update(|window, cx| window.open_dialog(cx, |dialog, _, _| dialog.title("Blur")));
        view.run_until_parked();
        view.simulate_keystrokes("enter");
        view.update(|window, _| window.blur());
        view.run_until_parked();
        view.update(|window, cx| {
            window.close_dialog(cx);
            gallery.read(cx).focus.focus(window);
        });
        view.run_until_parked();
        assert!(!took_apply(&mut view, &gallery));
        view.simulate_keystrokes("enter");
        assert!(
            took_apply(&mut view, &gallery),
            "Enter after focus loss behind a dialog did not apply"
        );
        press_up(&mut view, "enter");
    }

    /// Holds `key` through two repeats, then releases it. Wayland clients
    /// mark their repeats held (`marked`); X11 doesn't ([`repeat`]).
    fn hold(view: &mut VisualTestContext, key: &str, marked: bool) {
        view.simulate_keystrokes(key);
        for _ in 0..2 {
            view.simulate_event(gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
                is_held: marked,
            });
            view.run_until_parked();
        }
        press_up(view, key);
    }

    /// Issues #33 and #34: Enter held on the focused scope trigger opens the
    /// menu, on its key-up, with All wallpapers selected and nothing chosen.
    /// Held again, Enter chooses All wallpapers and returns focus to the
    /// trigger; its repeats and key-up don't open the menu again or apply.
    #[gpui::test]
    fn held_enter_opens_a_menu_without_choosing(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let trigger = "header/scope-menu";
        for marked in [false, true] {
            view.update(|_, cx| {
                gallery.update(cx, |g, cx| g.set_scope(browse::Scope::Favourites, cx))
            });
            view.run_until_parked();
            shift_tab_to(&mut view, &gallery, trigger);
            hold(&mut view, "enter", marked);
            assert!(
                focus_in(&mut view, "PopupMenu"),
                "a held Enter did not open the menu"
            );
            assert_eq!(
                scope(&mut view, &gallery),
                browse::Scope::Favourites,
                "a held Enter chose from the menu it opened"
            );
            hold(&mut view, "enter", marked);
            assert_eq!(
                scope(&mut view, &gallery),
                browse::Scope::All,
                "Enter did not choose the first item"
            );
            assert_eq!(
                focused_outside_popups(&mut view).as_deref(),
                Some(trigger),
                "a held Enter that chose an item opened the menu again"
            );
            assert!(!took_apply(&mut view, &gallery), "a held Enter applied");
        }
    }

    /// Issues #33 and #34: Space held on the focused Filters trigger opens the
    /// popover with focus inside it and toggles no filter. Escape held there
    /// closes it back to the trigger, and its repeats don't go on to the
    /// grid.
    #[gpui::test]
    fn held_space_opens_a_popover_that_a_held_escape_closes(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut view, gallery) = inspector_fixture(cx, tmp.path());
        let trigger = "header/filters";
        let filtered = |view: &mut VisualTestContext| {
            view.update(|_, cx| gallery.read(cx).query.has_active_filters())
        };
        for marked in [false, true] {
            shift_tab_to(&mut view, &gallery, trigger);
            hold(&mut view, "space", marked);
            assert!(
                focus_in(&mut view, "Popover"),
                "a held Space did not open Filters"
            );
            assert!(!filtered(&mut view), "a held Space toggled a filter");
            hold(&mut view, "escape", marked);
            assert_eq!(
                focused_outside_popups(&mut view).as_deref(),
                Some(trigger),
                "a held Escape left the Filters trigger"
            );
        }
    }

    /// Issues #33 and #34: Down held on a focused menu trigger opens the menu
    /// on its first item. The repeats belong to the press that moved focus
    /// into the menu, so they walk neither the menu nor the grid.
    #[gpui::test]
    fn held_down_opens_a_menu_on_its_first_item(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        // Rows of wallpapers, so Down on the grid would move the selection.
        let more = (2..=12).map(|n| wallpaper(&format!("10{n:02}"))).collect();
        let (mut view, gallery) = inspector_fixture_with(cx, tmp.path(), more);
        let selected =
            |view: &mut VisualTestContext| view.update(|_, cx| gallery.read(cx).selected);
        let state = |view: &mut VisualTestContext| {
            view.update(|_, cx| {
                let g = gallery.read(cx);
                (
                    g.query.scope.clone(),
                    g.prefs.sort_key,
                    g.output.as_ref().map(|key| key.label().to_owned()),
                )
            })
        };
        for marked in [false, true] {
            // Each trigger's first item differs from the state it shows.
            view.update(|_, cx| {
                gallery.update(cx, |g, cx| {
                    g.set_scope(browse::Scope::Favourites, cx);
                    g.set_sort_key(browse::SortKey::Size, cx);
                    g.output = Some(g.outputs[1].key());
                })
            });
            view.run_until_parked();
            for trigger in ["header/scope-menu", "header/sort-menu", "inspector/display"] {
                shift_tab_to(&mut view, &gallery, trigger);
                hold(&mut view, "down", marked);
                assert!(
                    focus_in(&mut view, "PopupMenu"),
                    "a held Down did not open {trigger}"
                );
                assert_eq!(selected(&mut view), 0, "a held Down moved the selection");
                press(&mut view, "enter");
                assert_eq!(
                    focused_outside_popups(&mut view).as_deref(),
                    Some(trigger),
                    "choosing from {trigger} left its trigger"
                );
            }
            let first_output = view.update(|_, cx| gallery.read(cx).outputs[0].key());
            assert_eq!(
                state(&mut view),
                (
                    browse::Scope::All,
                    browse::SortKey::Title,
                    Some(first_output.label().to_owned()),
                ),
                "a held Down walked a menu past its first item"
            );
        }
    }

    #[gpui::test]
    fn inspector_explains_confirmed_renderer_gaps(cx: &mut TestAppContext) {
        use renderer::capabilities::RendererGaps;
        let tmp = tempfile::tempdir().unwrap();
        let mut handlers = wallpaper("1001");
        handlers.audio_reactive = true;
        handlers.cursor_events = true;
        let mut web = wallpaper("1002");
        web.kind = "web".into();
        web.audio_reactive = true;
        web.cursor_events = true;
        let mut button = wallpaper("1003");
        button.cursor_button = true;
        let plain = wallpaper("1004");
        let items = vec![handlers, web, button, plain];
        let shown = |view: &mut VisualTestContext| {
            [
                "pointer-reactive",
                "cursor-notice",
                "audio-notice",
                "audio-hint",
            ]
            .into_iter()
            .filter(|name| view.debug_bounds(name).is_some())
            .collect::<Vec<_>>()
        };
        let tested = Some("r643.a0ddce58-2".to_owned());
        // Per gap probe, what each wallpaper's inspector shows.
        for (gaps, expected) in [
            (
                RendererGaps::default(),
                [
                    vec!["pointer-reactive", "audio-hint"],
                    vec!["audio-hint"],
                    vec!["pointer-reactive"],
                    vec![],
                ],
            ),
            (
                RendererGaps {
                    cursor_events: true,
                    tested_build: None,
                },
                [
                    vec!["pointer-reactive", "cursor-notice", "audio-hint"],
                    vec!["audio-hint"],
                    vec!["pointer-reactive"],
                    vec![],
                ],
            ),
            (
                RendererGaps {
                    cursor_events: false,
                    tested_build: tested.clone(),
                },
                [
                    vec!["pointer-reactive", "audio-notice"],
                    vec!["audio-hint"],
                    vec!["pointer-reactive", "cursor-notice"],
                    vec![],
                ],
            ),
            (
                RendererGaps {
                    cursor_events: true,
                    tested_build: tested.clone(),
                },
                [
                    vec!["pointer-reactive", "cursor-notice", "audio-notice"],
                    vec!["audio-hint"],
                    vec!["pointer-reactive", "cursor-notice"],
                    vec![],
                ],
            ),
        ] {
            // A fresh window per wallpaper: each starts with it selected.
            for (index, expected) in expected.iter().enumerate() {
                let mut env = test_env(tmp.path());
                let probed = gaps.clone();
                env.gaps_probe = Arc::new(move || probed.clone());
                let (window, gallery) =
                    open_gallery(cx, items.clone(), Vec::new(), Some(index), env);
                mark_all_safe(cx, window, &gallery, items.len());
                let mut view = VisualTestContext::from_window(window.into(), cx);
                let id = view.update(|_, cx| {
                    let gallery = gallery.read(cx);
                    gallery.items[gallery.selected].id.clone()
                });
                assert_eq!(id, items[index].id);
                assert_eq!(&shown(&mut view), expected, "{gaps:?} {id}");
                view.update(|_, cx| assert!(!gallery.read(cx).has_diagnostics()));
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn audio_reactive_inspector_opens_playback_settings(cx: &mut TestAppContext) {
        use gpui::{Modifiers, px, size};
        use gpui_component::WindowExt;

        let tmp = tempfile::tempdir().unwrap();
        let mut plain = wallpaper("1001");
        plain.audio_reactive = false;
        let mut reactive = wallpaper("1002");
        reactive.audio_reactive = true;
        let mut env = test_env(tmp.path());
        env.playback_probe = Arc::new(|| {
            Ok(renderer::playback::Capabilities {
                audio_processing: true,
                ..Default::default()
            })
        });
        let (window, gallery) = open_gallery(cx, vec![plain, reactive], Vec::new(), Some(0), env);
        mark_all_safe(cx, window, &gallery, 2);
        let mut view = VisualTestContext::from_window(window.into(), cx);
        view.simulate_resize(size(px(1080.), px(800.)));
        cx.run_until_parked();
        assert!(view.debug_bounds("audio-playback-link").is_none());

        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| g.select(1, cx));
            })
            .unwrap();
        cx.run_until_parked();
        assert!(view.debug_bounds("audio-playback-link").is_some());
        view.update(|window, _| {
            for _ in 0..32 {
                if window.context_stack().iter().any(|ctx| {
                    ctx.get("focus_target")
                        .is_some_and(|name| name == "inspector/playback")
                }) {
                    return;
                }
                window.focus_next();
            }
            panic!("Wallpaper playback must be reachable through the focus order");
        });
        let previous_focus = view.update(|window, cx| window.focused(cx));
        let previous_status = gallery.read_with(cx, |g, _| g.status.clone());
        view.simulate_keystrokes("enter");
        view.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        gallery.read_with(cx, |g, _| {
            assert_eq!(g.status, previous_status, "Enter must not apply")
        });
        view.update(|window, cx| assert!(window.has_active_dialog(cx)));
        let initial_focus = view.update(|window, cx| window.focused(cx).unwrap());
        view.simulate_keystrokes("tab");
        view.update(|window, cx| {
            assert!(!initial_focus.is_focused(window));
            assert!(initial_focus.contains_focused(window, cx));
            assert!(
                window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("PlaybackAudioProcessing"))
            );
        });
        press(&mut view, "escape");
        view.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
            assert_eq!(window.focused(cx), previous_focus);
        });
        let link = view.debug_bounds("audio-playback-link").unwrap();
        view.simulate_click(link.center(), Modifiers::default());
        view.update(|window, cx| assert!(window.has_active_dialog(cx)));
        press(&mut view, "escape");

        std::fs::write(tmp.path().join("playback.json"), "{").unwrap();
        view.simulate_click(link.center(), Modifiers::default());
        view.update(|window, cx| assert!(window.has_active_dialog(cx)));
        let alert_focus = view.update(|window, cx| window.focused(cx).unwrap());
        for _ in 0..3 {
            view.simulate_keystrokes("tab");
            view.update(|window, cx| assert!(alert_focus.contains_focused(window, cx)));
        }
        press(&mut view, "escape");
        view.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
            assert_eq!(window.focused(cx), previous_focus);
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn live_audio_reports_each_state_over_the_playback_dialog(cx: &mut TestAppContext) {
        use gpui::{Modifiers, px, size};
        use gpui_component::WindowExt;
        use renderer::audio::{Flags, Level, Output, RendererAudio, Status, Summary};

        let playing = RendererAudio {
            pid: 81,
            started_with: Flags {
                silent: false,
                automute: true,
                volume: Some(50),
                audio_processing: true,
            },
            outputs: vec![Output {
                label: "Scene sound (all displays)".into(),
                sink: "Synthetic sink".into(),
                volume: vec![40, 60],
                muted: false,
                paused: false,
                level: Level::Sound,
            }],
            captures: vec!["Monitor of Synthetic sink".into()],
            automuting_apps: Vec::new(),
            summary: Summary::Playing {
                sink: "Synthetic sink".into(),
            },
        };
        let states = [
            (Status::NotRunning, "live-audio-not_running"),
            (Status::NoRenderer, "live-audio-no_renderer"),
            (Status::ToolsMissing, "live-audio-tools_missing"),
            (
                Status::ServerUnavailable {
                    detail: "pactl failed (exit status: 1).".into(),
                },
                "live-audio-server_unavailable",
            ),
            (
                Status::Ready {
                    renderers: vec![playing.clone()],
                },
                "live-audio-renderer-0",
            ),
            (
                Status::Ready {
                    renderers: vec![playing.clone(), playing],
                },
                "live-audio-renderer-1",
            ),
        ];
        let queue = Arc::new(std::sync::Mutex::new(
            states
                .iter()
                .map(|(status, _)| status.clone())
                .collect::<std::collections::VecDeque<_>>(),
        ));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tmp = tempfile::tempdir().unwrap();
        let mut env = test_env(tmp.path());
        let (next, counter) = (queue.clone(), calls.clone());
        env.audio_probe = Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            next.lock().unwrap().pop_front().unwrap()
        });
        let (window, _) = open_gallery(cx, vec![wallpaper("1001")], Vec::new(), Some(0), env);
        let mut view = VisualTestContext::from_window(window.into(), cx);
        view.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
        view.simulate_keystrokes("ctrl-shift-p");
        cx.run_until_parked();
        let playback = view.update(|window, cx| window.focused(cx).unwrap());
        let opener = view.update(|window, cx| {
            for _ in 0..32 {
                if window
                    .context_stack()
                    .iter()
                    .any(|ctx| ctx.contains("PlaybackLiveAudio"))
                {
                    return window.focused(cx).unwrap();
                }
                window.focus_next();
            }
            panic!("Check live audio must be reachable through the focus order");
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        view.simulate_keystrokes("enter");
        view.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        let live = view.update(|window, cx| window.focused(cx).unwrap());
        view.update(|window, cx| assert!(!playback.contains_focused(window, cx)));
        cx.run_until_parked();

        for (index, (_, selector)) in states.iter().enumerate() {
            if index > 0 {
                let refresh = view.debug_bounds("live-audio-refresh").unwrap();
                view.simulate_click(refresh.center(), Modifiers::default());
                cx.run_until_parked();
            }
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), index + 1);
            view.update(|window, _| window.refresh());
            cx.run_until_parked();
            // Selectors are new per state: gpui keeps old debug bounds.
            assert!(view.debug_bounds(selector).is_some(), "{selector}");
        }

        view.update(|window, _| live.focus(window));
        for _ in 0..4 {
            view.simulate_keystrokes("tab");
            view.update(|window, cx| assert!(live.contains_focused(window, cx)));
        }
        press(&mut view, "escape");
        cx.run_until_parked();
        view.update(|window, cx| {
            assert!(window.has_active_dialog(cx), "Escape closed both dialogs");
            assert!(
                opener.is_focused(window),
                "focus did not return to the button"
            );
        });
        press(&mut view, "escape");
        view.update(|window, cx| assert!(!window.has_active_dialog(cx)));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn playback_ignore_list_spans_the_dialog(cx: &mut TestAppContext) {
        use gpui::{px, size};

        let tmp = tempfile::tempdir().unwrap();
        for keep_playing in [true, false] {
            std::fs::write(
                tmp.path().join("playback.json"),
                format!(r#"{{"version":2,"keep_playing_fullscreen":{keep_playing}}}"#),
            )
            .unwrap();
            let (window, _) = open_gallery(
                cx,
                vec![wallpaper("1001")],
                Vec::new(),
                Some(0),
                test_env(tmp.path()),
            );
            let mut view = VisualTestContext::from_window(window.into(), cx);
            view.simulate_resize(size(px(1280.), px(800.)));
            cx.run_until_parked();
            view.simulate_keystrokes("ctrl-shift-p");
            cx.run_until_parked();
            view.update(|window, _| window.refresh());
            cx.run_until_parked();
            let bounds = view.debug_bounds("playback-ignore-input").unwrap();
            assert!(
                bounds.size.width > px(400.),
                "keep playing {keep_playing}: {bounds:?}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn parallax_follows_pointer_interaction_in_playback_settings(cx: &mut TestAppContext) {
        use gpui::{Modifiers, px, size};
        use gpui_component::WindowExt;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("playback.json");
        fn saved(
            cx: &mut TestAppContext,
            dir: &std::path::Path,
            clicks: &[&'static str],
        ) -> String {
            let (window, _) = open_gallery(
                cx,
                vec![wallpaper("1001")],
                Vec::new(),
                Some(0),
                test_env(dir),
            );
            let mut view = VisualTestContext::from_window(window.into(), cx);
            view.simulate_resize(size(px(1280.), px(800.)));
            cx.run_until_parked();
            view.simulate_keystrokes("ctrl-shift-p");
            cx.run_until_parked();
            for selector in clicks {
                view.update(|window, _| window.refresh());
                cx.run_until_parked();
                let button = view.debug_bounds(selector).unwrap();
                view.simulate_click(button.center(), Modifiers::default());
                cx.run_until_parked();
            }
            view.update(|window, _| window.refresh());
            cx.run_until_parked();
            let save = view.debug_bounds("playback-save").unwrap();
            view.simulate_click(save.center(), Modifiers::default());
            cx.run_until_parked();
            view.update(|window, cx| assert!(!window.has_active_dialog(cx)));
            std::fs::read_to_string(dir.join("playback.json")).unwrap()
        }

        // Parallax is fixed off while the pointer is off, whether it was turned
        // off in this dialog or saved off.
        let toggled = saved(
            cx,
            tmp.path(),
            &[
                "pointer-interaction-1",
                "scene-parallax-1",
                "pointer-interaction-0",
            ],
        );
        assert!(
            !toggled.contains("disable_mouse") && !toggled.contains("disable_parallax"),
            "{toggled}"
        );
        std::fs::write(&path, r#"{"version":2,"disable_mouse":true}"#).unwrap();
        let pointer_on = saved(
            cx,
            tmp.path(),
            &["scene-parallax-1", "pointer-interaction-0"],
        );
        assert!(
            !pointer_on.contains("disable_mouse") && !pointer_on.contains("disable_parallax"),
            "{pointer_on}"
        );
        let parallax_off = saved(cx, tmp.path(), &["scene-parallax-1"]);
        assert!(
            parallax_off.contains(r#""disable_parallax": true"#)
                && !parallax_off.contains("disable_mouse"),
            "{parallax_off}"
        );
    }

    /// Issue #23: every control Tab reaches in the automation editor's
    /// scrolling options is scrolled fully into view.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn tab_scrolls_automation_options_into_view(cx: &mut TestAppContext) {
        use gpui::{px, size};

        let tmp = tempfile::tempdir().unwrap();
        let env = test_env(tmp.path());
        let wallpapers: Vec<String> = (0..12).map(|id| format!("\"{}\"", 2000 + id)).collect();
        std::fs::write(
            env.assignments_path.with_file_name("playlists.json"),
            format!(
                r#"{{"playlists": {{"Long": {{"wallpapers": [{}], "interval_seconds": 300, "shuffled": false, "synchronized": false}}}}, "selected_playlist": "Long", "schedules": {{}}, "applications": {{}}, "shortcut_profile": null}}"#,
                wallpapers.join(", ")
            ),
        )
        .unwrap();
        let (window, _) = open_gallery(cx, vec![wallpaper("1001")], Vec::new(), Some(0), env);
        let mut view = VisualTestContext::from_window(window.into(), cx);
        // Narrow and short: wrapping field rows are taller than the options area.
        view.simulate_resize(size(px(700.), px(480.)));
        cx.run_until_parked();
        view.simulate_keystrokes("ctrl-shift-l");
        cx.run_until_parked();
        let area = view.debug_bounds("automation-options").unwrap();
        assert!(
            area.size.height < px(120.),
            "the options must scroll: {area:?}"
        );
        let mut checked = tab_through_area(&mut view, "tab", "automation-options", 80, |_, _| None);
        checked.extend(tab_through_area(
            &mut view,
            "shift-tab",
            "automation-options",
            80,
            |_, _| None,
        ));
        for name in [
            "automation/field-Playlist to rotate",
            "automation/field-Display targets",
            "automation/playlist-11",
        ] {
            assert!(
                checked.iter().any(|checked| checked == name),
                "Tab never reached {name}: {checked:?}"
            );
        }
    }

    /// Issue #23: Tab scrolls a playback option below the fold into view,
    /// and wrapping around scrolls the first option back into view.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn tab_scrolls_playback_options_into_view(cx: &mut TestAppContext) {
        use gpui::{px, size};

        let tmp = tempfile::tempdir().unwrap();
        let (window, _) = open_gallery(
            cx,
            vec![wallpaper("1001")],
            Vec::new(),
            Some(0),
            test_env(tmp.path()),
        );
        let mut view = VisualTestContext::from_window(window.into(), cx);
        view.simulate_resize(size(px(820.), px(560.)));
        cx.run_until_parked();
        view.simulate_keystrokes("ctrl-shift-p");
        cx.run_until_parked();
        let area = view.debug_bounds("playback-options").unwrap();
        let below = view.debug_bounds("row-Audio processing").unwrap();
        assert!(
            below.bottom() > area.bottom(),
            "{below:?} starts in {area:?}"
        );
        // Forward past the last option and around to the first, then back.
        let mut reached = tab_through_area(&mut view, "tab", "playback-options", 40, |_, _| None);
        reached.extend(tab_through_area(
            &mut view,
            "shift-tab",
            "playback-options",
            40,
            |_, _| None,
        ));
        for name in [
            "playback/Frame limit (FPS)",
            "playback/Ignore fullscreen apps",
            "playback/Audio processing",
        ] {
            assert!(
                reached.iter().any(|reached| reached == name),
                "Tab never reached {name}: {reached:?}"
            );
        }
    }

    #[gpui::test]
    fn renderer_cef_warning_targets_web_wallpapers_and_reprobes_on_refresh(
        cx: &mut TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let affected = Arc::new(AtomicBool::new(true));
        let probe_flag = affected.clone();
        let mut env = test_env(tmp.path());
        env.renderer_probe = Arc::new(move || {
            if probe_flag.load(std::sync::atomic::Ordering::Relaxed) {
                affected_renderer_diag()
            } else {
                ok_renderer_diag()
            }
        });
        let mut unsupported_web =
            wallpaper_with("1002", "Broken Web", "web", &[], "", Some("Everyone"));
        unsupported_web.unsupported = Some("Missing main wallpaper file in project.json.".into());
        let scene_and_unsupported_web = vec![
            wallpaper_with("1001", "Calm Scene", "scene", &[], "", Some("Everyone")),
            unsupported_web,
        ];
        env.scanner = Arc::new(|_| {
            (
                vec![
                    wallpaper_with("1001", "Calm Scene", "scene", &[], "", Some("Everyone")),
                    wallpaper_with("2002", "DVD Web", "web", &[], "", Some("Everyone")),
                ],
                Vec::new(),
            )
        });

        // Scene + unsupported-web library stays quiet in header diagnostics even when renderer is affected.
        let (window, gallery) = open_gallery(
            cx,
            scene_and_unsupported_web,
            Vec::new(),
            Some(0),
            env.clone(),
        );
        mark_all_safe(cx, window, &gallery, 2);
        gallery.read_with(cx, |g, _| {
            assert!(g.renderer_web_diagnostic().is_some());
            assert!(!g.has_renderer_web_warning());
            assert!(!g.has_diagnostics());
            assert!(g.renderer_warning_for(&g.items[0]).is_none());
            assert!(g.renderer_warning_for(&g.items[1]).is_none());
        });

        // Refresh brings in a web wallpaper -> header diagnostic activates and inspector warns on web only.
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| g.refresh_library(cx));
            })
            .unwrap();
        cx.run_until_parked();
        gallery.read_with(cx, |g, _| {
            assert!(g.has_renderer_web_warning());
            assert!(g.has_diagnostics());
            assert!(g.renderer_warning_for(&g.items[0]).is_none());
            assert!(g.renderer_warning_for(&g.items[1]).is_some());
        });

        // After renderer upgrade (probe now Ok), refreshing clears the warning without relaunch.
        affected.store(false, std::sync::atomic::Ordering::Relaxed);
        window
            .update(cx, |_, _, cx| {
                gallery.update(cx, |g, cx| g.refresh_library(cx));
            })
            .unwrap();
        cx.run_until_parked();
        gallery.read_with(cx, |g, _| {
            assert!(!g.has_renderer_web_warning());
            assert!(!g.has_diagnostics());
            assert!(g.renderer_warning_for(&g.items[1]).is_none());
        });
    }
}
