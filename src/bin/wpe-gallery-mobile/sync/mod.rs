//! Touch UI for Steam discovery and optional transfers from a paired PC.
mod protocol;
mod view;

use crate::{Gallery, backend, browse};
use gpui::{Context, ScrollHandle, Task, UniformListScrollHandle, Window};
use protocol::{Request, Source, Status};
use std::{net::Ipv4Addr, time::Duration};

#[derive(Clone, Debug, Default, PartialEq)]
enum Page {
    #[default]
    Overview,
    Pair,
    Compare(String),
    Settings,
    Forget,
    Remove {
        id: String,
        title: String,
    },
}

#[derive(Default)]
pub struct State {
    pub open: bool,
    inactive: bool,
    data: Status,
    ready: bool,
    page: Page,
    host: String,
    error: Option<String>,
    pending: bool,
    transfer: bool,
    generation: u64,
    poll: Option<Task<()>>,
    list: UniformListScrollHandle,
    panel: ScrollHandle,
}

impl State {
    fn busy(&self) -> bool {
        self.transfer || self.data.busy
    }

    fn catalog(&self) -> bool {
        self.data.source == Source::Pc
            && (self.data.paired || self.data.items.iter().any(|item| item.installed))
            && self.page == Page::Overview
    }

    pub fn scroll(&self) -> ScrollHandle {
        if self.catalog() {
            self.list.0.borrow().base_handle.clone()
        } else {
            self.panel.clone()
        }
    }

    fn available(&self, request: &Request) -> bool {
        if *request == Request::Pause {
            return self.busy() && !self.pending;
        }
        if self.pending {
            return false;
        }
        if *request == Request::Status {
            return true;
        }
        if !self.ready || self.busy() {
            return false;
        }
        match request {
            Request::Source(_) => true,
            Request::OpenSteam => self.data.source == Source::Steam && self.data.persistent,
            _ if self.data.source != Source::Pc => false,
            Request::Trust => {
                matches!(&self.page, Page::Compare(code) if code == &self.data.code && !code.is_empty())
            }
            Request::Pair(ip) => {
                !self.data.paired && ip.parse::<Ipv4Addr>().is_ok_and(|a| a.is_private())
            }
            Request::Limit(n) => (64..=65536).contains(n),
            Request::Auto(enabled) => !enabled || (self.data.persistent && self.data.paired),
            Request::Wifi(_) => true,
            Request::Forget => matches!(self.page, Page::Forget | Page::Compare(_)),
            Request::Remove(id) => {
                matches!(&self.page, Page::Remove{id: selected, ..} if selected == id)
            }
            _ if !self.data.paired => false,
            Request::Sync => self.catalog() && self.data.counts().0 > 0 && !self.data.paused,
            Request::Resume => self.catalog() && self.data.paused,
            _ => self.catalog(),
        }
    }
}

impl Gallery {
    pub fn sync_open(&mut self, cx: &mut Context<Self>) {
        self.sync.open = true;
        self.sync_view(Page::Overview, cx);
        self.sync_request(Request::Status, cx);
    }

    pub fn sync_close(&mut self) {
        self.sync.open = false;
        self.sync.poll = None;
        self.sync.page = Page::Overview;
        self.gestures.stop();
    }

    pub fn sync_back(&mut self, cx: &mut Context<Self>) {
        match self.sync.page {
            Page::Overview => {
                self.sync_close();
                cx.notify();
            }
            Page::Forget => self.sync_view(Page::Settings, cx),
            Page::Compare(_) => self.sync_request(Request::Forget, cx),
            _ => self.sync_view(Page::Overview, cx),
        }
    }

    pub fn sync_focus(&mut self, active: bool, cx: &mut Context<Self>) {
        self.sync.inactive = !active;
        if !active {
            self.sync.poll = None;
        } else if self.sync.open && !matches!(self.sync.page, Page::Compare(_)) {
            self.sync_request(Request::Status, cx);
        }
    }

    fn show_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_close();
        self.query.scope = browse::Scope::All;
        self.assigned_only = false;
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.filter(true, cx);
    }

    fn sync_view(&mut self, page: Page, cx: &mut Context<Self>) {
        self.gestures.stop();
        self.sync.page = page;
        self.sync.panel = ScrollHandle::new();
        self.sync.error = None;
        cx.notify();
    }

    fn poll_transfer(&mut self, cx: &mut Context<Self>) {
        self.sync.poll = None;
        if self.sync.open && !self.sync.inactive && self.sync.busy() {
            self.sync.poll = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = this.update(cx, |this, cx| this.sync_request(Request::Status, cx));
            }));
        }
    }

    fn sync_request(&mut self, request: Request, cx: &mut Context<Self>) {
        if !self.sync.available(&request) {
            return;
        }
        let transfer = matches!(request, Request::Sync | Request::Resume);
        let poll = request == Request::Status;
        if !poll {
            self.sync.generation = self.sync.generation.wrapping_add(1);
            self.sync.transfer = transfer;
        }
        let generation = self.sync.generation;
        self.sync.pending = !transfer && !(poll && self.sync.busy());
        self.sync.error = None;
        if transfer {
            self.poll_transfer(cx);
        }
        let command = request.clone();
        let work = cx.background_executor().spawn(async move { command.run() });
        cx.spawn(async move |this, cx| {
            let response = work.await;
            let _ = this.update(cx, |this, cx| {
                if generation != this.sync.generation {
                    return;
                }
                this.sync.pending = false;
                if transfer {
                    // A queued progress sample must not override completion.
                    this.sync.generation = this.sync.generation.wrapping_add(1);
                    this.sync.transfer = false;
                }
                let data = match response {
                    Ok(data) => data,
                    Err(error) => {
                        this.sync.error = Some(if backend::missing(&error) {
                            "Install nx-wall-sync to connect Steam or a PC.".into()
                        } else {
                            "Sync is unavailable. Check the helper and try again.".into()
                        });
                        this.sync.poll = None;
                        cx.notify();
                        return;
                    }
                };
                let success = data.ok;
                this.sync.data = data;
                this.sync.ready = true;
                if success {
                    match request {
                        Request::Pair(_) | Request::Status
                            if !this.sync.data.code.is_empty()
                                && this.sync.data.source == Source::Pc
                                && !this.sync.data.paired =>
                        {
                            this.sync_view(Page::Compare(this.sync.data.code.clone()), cx);
                        }
                        Request::Trust => {
                            this.sync_view(Page::Overview, cx);
                            this.sync_request(Request::Refresh, cx);
                        }
                        Request::Forget | Request::Source(_) => {
                            this.sync.host.clear();
                            this.sync.list = UniformListScrollHandle::new();
                            this.sync_view(Page::Overview, cx);
                        }
                        Request::Remove(_) => this.sync_view(Page::Overview, cx),
                        _ => {}
                    }
                }
                if !success && matches!(request, Request::Trust) && this.sync.data.code.is_empty() {
                    this.sync_view(Page::Overview, cx);
                }
                if matches!(
                    request,
                    Request::Sync | Request::Resume | Request::Pause | Request::Remove(_)
                ) {
                    this.refresh(cx);
                }
                this.poll_transfer(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_is_bound_to_current_code_and_selected_project() {
        let mut state = State {
            ready: true,
            ..Default::default()
        };
        assert!(!state.available(&Request::OpenSteam));
        state.data.persistent = true;
        assert!(state.available(&Request::OpenSteam));
        state.data.source = Source::Pc;
        state.data.code = "321 654".into();
        assert!(!state.available(&Request::Trust));
        state.page = Page::Compare("321 654".into());
        assert!(state.available(&Request::Trust));
        state.data.code = "123 456".into();
        assert!(!state.available(&Request::Trust));
        state.page = Page::Remove {
            id: "one".into(),
            title: "First".into(),
        };
        assert!(!state.available(&Request::Remove("two".into())));
        assert!(state.available(&Request::Remove("one".into())));
        state.data.persistent = false;
        assert!(!state.available(&Request::Auto(true)));
        state.transfer = true;
        assert!(state.available(&Request::Pause));
        assert!(!state.available(&Request::Source(Source::Steam)));
    }
}
