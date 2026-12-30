//! Web pages beside the work. A page's engine only runs while its tab is in
//! use: one that was not looked at for a while is put to sleep, and loads
//! again when it is shown.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use futures::{StreamExt as _, channel::mpsc};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use gpui_webview::WebView;
use ruang_client::local_port;
use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebViewBuilder};

use crate::{
    hosts::Wish,
    pill::{Pill, act, strip},
};

/// The shortcuts that work in a page as they do beside it. A page gets the
/// keys first and could make them up, so these only change what is shown.
const KEYS: [&str; 11] = [
    "ctrl-tab",
    "ctrl-shift-tab",
    "ctrl-shift-b",
    "ctrl-shift-e",
    "ctrl-shift-h",
    "ctrl-shift-l",
    "ctrl-shift-m",
    "ctrl-shift-p",
    "ctrl-shift-s",
    "ctrl-`",
    "f11",
];

/// Has a page pass those keys on.
fn key_script() -> String {
    format!(
        "addEventListener('keydown', event => {{
            if (event.altKey || event.metaKey) return;
            const name = (event.ctrlKey ? 'ctrl-' : '') + (event.shiftKey ? 'shift-' : '')
                + event.key.toLowerCase();
            if (!{KEYS:?}.includes(name)) return;
            event.preventDefault();
            event.stopImmediatePropagation();
            window.ipc.postMessage(name);
        }}, true);"
    )
}

const SLEEP_AFTER: Duration = Duration::from_secs(5 * 60);

enum PageEvent {
    Title(usize, String),
    Loading(usize, String),
    Loaded(usize, String),
    Open(String),
    Key(&'static str),
}

struct Page {
    id: usize,
    url: String,
    title: SharedString,
    loading: bool,
    view: Option<Entity<WebView>>,
    seen: Instant,
}

pub struct Browser {
    pages: Vec<Page>,
    active: usize,
    scroll: ScrollHandle,
    next: usize,
    address: Entity<InputState>,
    /// The panel is open.
    shown: bool,
    /// Something of the app lies over it. Pages are windows of their own on
    /// Windows and would cover it.
    covered: bool,
    context: WebContext,
    search: String,
    events: mpsc::UnboundedSender<PageEvent>,
    sleeper: Option<Task<()>>,
    _address: Subscription,
}

impl EventEmitter<Wish> for Browser {}

/// The address for what was typed: one as it is, or a search.
pub fn address(text: &str, search: &str) -> String {
    let text = text.trim();
    let has_scheme = text.split_once(':').is_some_and(|(scheme, rest)| {
        rest.starts_with("//") || matches!(scheme, "about" | "data" | "view-source")
    });
    if has_scheme {
        return text.to_owned();
    }
    let host = text.split(['/', '?', '#']).next().unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    let is_ip =
        name.split('.').count() == 4 && name.split('.').all(|part| part.parse::<u8>().is_ok());
    if name == "localhost" || is_ip {
        return format!("http://{text}");
    }
    let has_port = host.split_once(':').is_some_and(|(_, port)| port.parse::<u16>().is_ok());
    let is_name = name.split_once('.').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty());
    if !text.contains(char::is_whitespace) && (is_name || has_port) {
        return format!("{}://{text}", if has_port { "http" } else { "https" });
    }
    let mut url = search.to_owned();
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                url.push(char::from(byte));
            }
            byte => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

impl Browser {
    pub fn new(
        data: PathBuf,
        search: String,
        urls: Vec<String>,
        active: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("Alamat atau kata pencarian"));
        let subscription = cx.subscribe_in(&address, window, |this, input, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let text = input.read(cx).value();
                if !text.trim().is_empty() {
                    let url = self::address(&text, &this.search);
                    this.go(url, window, cx);
                }
            }
        });
        let (events, mut received) = mpsc::unbounded();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = received.next().await {
                let handled =
                    this.update_in(cx, |this, window, cx| this.on_page(event, window, cx));
                if handled.is_err() {
                    return;
                }
            }
        })
        .detach();
        let mut this = Self {
            pages: Vec::new(),
            active: 0,
            scroll: ScrollHandle::new(),
            next: 0,
            address,
            shown: false,
            covered: false,
            context: WebContext::new(Some(data)),
            search,
            events,
            sleeper: None,
            _address: subscription,
        };
        for url in urls {
            this.add(url);
        }
        this.active = active.min(this.pages.len().saturating_sub(1));
        this
    }

    /// The addresses of the tabs, and which is shown, to open again next time.
    pub fn saved(&self) -> (Vec<String>, usize) {
        (self.pages.iter().map(|page| page.url.clone()).collect(), self.active)
    }

    fn add(&mut self, url: String) {
        let id = self.next;
        self.next += 1;
        self.pages.push(Page {
            id,
            title: title_of(&url),
            url,
            loading: false,
            view: None,
            seen: Instant::now(),
        });
    }

    /// Opens an address, in the tab that has it already if there is one.
    pub fn open(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        match self.pages.iter().position(|page| page.url == url) {
            Some(index) => self.active = index,
            None => {
                self.add(url);
                self.active = self.pages.len() - 1;
            }
        }
        self.sync(window, cx);
        cx.emit(Wish::Changed);
    }

    /// Whether a tab is at a port of this device.
    pub fn uses_port(&self, port: u16) -> bool {
        self.pages.iter().any(|page| port_of(&page.url) == Some(port))
    }

    /// Loads the tabs at ports that are open again, which may have changed.
    pub fn ports_opened(&mut self, ports: &[(u16, u16)], cx: &mut Context<Self>) {
        for page in &mut self.pages {
            let Some((scheme, port, path)) = local_port(&page.url) else { continue };
            let Some((_, now)) = ports.iter().find(|(before, _)| *before == port) else { continue };
            page.url = format!("{scheme}://localhost:{now}{path}");
            if let Some(view) = &page.view {
                view.update(cx, |view, _| view.load_url(&page.url));
            }
        }
        cx.notify();
    }

    pub fn set_shown(&mut self, shown: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown != shown {
            self.shown = shown;
            self.sync(window, cx);
        }
    }

    pub fn set_covered(&mut self, covered: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.covered != covered {
            self.covered = covered;
            self.sync(window, cx);
        }
    }

    pub fn focus_address(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |address, cx| {
            address.focus(window, cx);
            address.select_all(window, cx);
        });
    }

    fn go(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.pages.get_mut(self.active) else {
            self.open(url, window, cx);
            return;
        };
        page.url.clone_from(&url);
        page.title = title_of(&url);
        if let Some(view) = &page.view {
            view.update(cx, |view, _| view.load_url(&url));
        }
        self.sync(window, cx);
        cx.emit(Wish::Changed);
    }

    /// Makes the engines fit what is shown: the active page has one, and only
    /// it is visible.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.shown && !self.covered;
        if self.shown && self.pages.get(self.active).is_some_and(|page| page.view.is_none()) {
            self.wake(window, cx);
        }
        for (index, page) in self.pages.iter_mut().enumerate() {
            let Some(view) = &page.view else { continue };
            let show = visible && index == self.active;
            view.update(cx, |view, _| {
                if view.visible() != show {
                    let _ = view.set_visible(show);
                }
            });
            if self.shown && index == self.active {
                page.seen = Instant::now();
            }
        }
        if let Some(page) = self.pages.get(self.active) {
            let url = page.url.clone();
            self.address.update(cx, |address, cx| {
                if address.value() != url {
                    address.set_value(url, window, cx);
                }
            });
        }
        self.schedule_sleep(cx);
        cx.notify();
    }

    fn wake(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = &mut self.pages[self.active];
        let id = page.id;
        let send = |events: &mpsc::UnboundedSender<PageEvent>, event| {
            let _ = events.unbounded_send(event);
        };
        let (titles, loads, windows, keys) =
            (self.events.clone(), self.events.clone(), self.events.clone(), self.events.clone());
        let builder = WebViewBuilder::new_with_web_context(&mut self.context)
            .with_url(&page.url)
            .with_devtools(true)
            .with_initialization_script(key_script())
            .with_ipc_handler(move |message| {
                if let Some(key) = KEYS.iter().find(|key| *key == message.body()) {
                    send(&keys, PageEvent::Key(key));
                }
            })
            .with_document_title_changed_handler(move |title| {
                send(&titles, PageEvent::Title(id, title));
            })
            .with_on_page_load_handler(move |event, url| {
                let event = match event {
                    PageLoadEvent::Started => PageEvent::Loading(id, url),
                    PageLoadEvent::Finished => PageEvent::Loaded(id, url),
                };
                send(&loads, event);
            })
            // As a tab here rather than a window of its own.
            .with_new_window_req_handler(move |url, _| {
                send(&windows, PageEvent::Open(url));
                NewWindowResponse::Deny
            });
        match WebView::build(builder, window, cx) {
            Ok(view) => {
                page.view = Some(cx.new(|_| view));
                page.loading = true;
            }
            Err(error) => {
                cx.emit(Wish::Error(format!("Halaman tidak bisa dibuka: {error}")));
            }
        }
    }

    fn on_page(&mut self, event: PageEvent, window: &mut Window, cx: &mut Context<Self>) {
        let page = |id: usize, pages: &mut Vec<Page>| pages.iter().position(|page| page.id == id);
        match event {
            PageEvent::Open(url) => {
                self.open(url, window, cx);
                return;
            }
            PageEvent::Key(key) => {
                if let Some(view) = self.view() {
                    let _ = view.read(cx).raw().focus_parent();
                }
                if let Ok(key) = Keystroke::parse(key) {
                    // After this, as the workspace may change this view.
                    window.defer(cx, move |window, cx| {
                        window.dispatch_keystroke(key, cx);
                    });
                }
                return;
            }
            PageEvent::Title(id, title) => {
                if let Some(index) = page(id, &mut self.pages).filter(|_| !title.is_empty()) {
                    self.pages[index].title = title.into();
                }
            }
            PageEvent::Loading(id, url) | PageEvent::Loaded(id, url)
                if url.is_empty() || url == "about:blank" =>
            {
                if let Some(index) = page(id, &mut self.pages) {
                    self.pages[index].loading = false;
                }
            }
            PageEvent::Loading(id, url) => {
                if let Some(index) = page(id, &mut self.pages) {
                    self.pages[index].loading = true;
                    self.moved(index, url, window, cx);
                }
            }
            PageEvent::Loaded(id, url) => {
                if let Some(index) = page(id, &mut self.pages) {
                    self.pages[index].loading = false;
                    self.moved(index, url, window, cx);
                }
            }
        }
        cx.notify();
    }

    fn moved(&mut self, index: usize, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pages[index].url.clone_from(&url);
        if index == self.active {
            self.address.update(cx, |address, cx| {
                // Not while someone types a new address.
                if !address.focus_handle(cx).is_focused(window) {
                    address.set_value(url, window, cx);
                }
            });
        }
        cx.emit(Wish::Changed);
    }

    /// Puts pages to sleep once they are out of sight for long enough. There
    /// is no timer while no such page exists.
    fn schedule_sleep(&mut self, cx: &mut Context<Self>) {
        let idle = self
            .pages
            .iter()
            .enumerate()
            .filter(|(index, page)| page.view.is_some() && !(self.shown && *index == self.active))
            .map(|(_, page)| page.seen)
            .min();
        let Some(oldest) = idle else {
            self.sleeper = None;
            return;
        };
        let wait = SLEEP_AFTER.saturating_sub(oldest.elapsed()) + Duration::from_secs(1);
        self.sleeper = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                let (shown, active) = (this.shown, this.active);
                for (index, page) in this.pages.iter_mut().enumerate() {
                    if !(shown && index == active) && page.seen.elapsed() >= SLEEP_AFTER {
                        page.view = None;
                        page.loading = false;
                    }
                }
                this.schedule_sleep(cx);
                cx.notify();
            });
        }));
    }

    fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.pages.remove(index);
        if self.active > index || self.active >= self.pages.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.sync(window, cx);
        cx.emit(Wish::Changed);
    }

    fn view(&self) -> Option<Entity<WebView>> {
        self.pages.get(self.active)?.view.clone()
    }
}

fn port_of(url: &str) -> Option<u16> {
    local_port(url).map(|(_, port, _)| port)
}

fn title_of(url: &str) -> SharedString {
    let text = url.split_once("://").map_or(url, |(_, rest)| rest);
    let text = text.trim_end_matches('/');
    if text.is_empty() { "Tab baru".into() } else { text.to_owned().into() }
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.view();
        let theme = cx.theme();
        let url = self.pages.get(self.active).map(|page| page.url.clone());
        let pills = self
            .pages
            .iter()
            .enumerate()
            .map(|(index, page)| {
                let active = index == self.active;
                let click = act(cx, move |this: &mut Self, window, cx| {
                    this.active = index;
                    this.sync(window, cx);
                    cx.emit(Wish::Changed);
                });
                let close = act(cx, move |this: &mut Self, window, cx| {
                    this.close(index, window, cx);
                });
                Pill::new(format!("page-{}", page.id), page.title.clone(), click)
                    .active(active)
                    .dim(page.view.is_none() && !active)
                    .on_close("Tutup", close)
            })
            .collect();
        let tabs =
            h_flex().flex_none().p_1().gap_1().child(strip("pages", &self.scroll, pills)).child(
                Button::new("new-page")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip("Tab baru")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.add("about:blank".to_owned());
                        this.active = this.pages.len() - 1;
                        this.sync(window, cx);
                        this.focus_address(window, cx);
                    })),
            );
        let tool = |id: &'static str, icon: IconName, tip: &'static str| {
            Button::new(id).ghost().small().icon(icon).tooltip(tip).disabled(view.is_none())
        };
        let bar = h_flex()
            .p_1()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .child(tool("back", IconName::ChevronLeft, "Kembali").on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(view) = this.view() {
                        view.update(cx, |view, _| drop(view.back()));
                    }
                },
            )))
            .child(tool("forward", IconName::ChevronRight, "Maju").on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(view) = this.view() {
                        view.update(cx, |view, _| drop(view.forward()));
                    }
                },
            )))
            .child(tool("reload", IconName::RefreshCw, "Muat ulang").on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(view) = this.view() {
                        drop(view.read(cx).raw().reload());
                    }
                },
            )))
            .child(
                Button::new("live-server")
                    .ghost()
                    .small()
                    .icon(IconName::Play)
                    .tooltip("Live server proyek ini")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Wish::LiveServer))),
            )
            .child(div().flex_1().min_w_0().child(Input::new(&self.address).small()))
            .child(tool("devtools", IconName::Settings2, "Alat pengembang").on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(view) = this.view() {
                        view.read(cx).raw().open_devtools();
                    }
                },
            )))
            .child(
                Button::new("external")
                    .ghost()
                    .small()
                    .icon(IconName::ExternalLink)
                    .tooltip("Buka di browser utama")
                    .disabled(url.is_none())
                    .on_click(move |_, _, cx| {
                        if let Some(url) = &url {
                            cx.open_url(url);
                        }
                    }),
            );
        let content = match (&view, self.covered) {
            (Some(view), false) => view.clone().into_any_element(),
            _ => div()
                .size_full()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .when(self.pages.is_empty(), |this| {
                    this.child("Ketik alamat di atas, atau Ctrl+klik alamat di terminal.")
                })
                .into_any_element(),
        };
        v_flex().size_full().child(tabs).child(bar).child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    // GPUI has a `test` of its own.
    use core::prelude::v1::test;

    use super::address;

    #[test]
    fn tells_addresses_from_searches() {
        let go = |text| address(text, "https://s/?q=");
        assert_eq!(go("https://a.b/c d"), "https://a.b/c d");
        assert_eq!(go("localhost:5173/x"), "http://localhost:5173/x");
        assert_eq!(go("127.0.0.1"), "http://127.0.0.1");
        assert_eq!(go("devbox:3000"), "http://devbox:3000");
        assert_eq!(go("docs.rs/serde"), "https://docs.rs/serde");
        assert_eq!(go("about:blank"), "about:blank");
        assert_eq!(go("rust lifetimes"), "https://s/?q=rust%20lifetimes");
        assert_eq!(go("a.b c"), "https://s/?q=a.b%20c");
        assert_eq!(go("tokio"), "https://s/?q=tokio");
    }
}
