mod briefing;
mod clipboard;
use clipboard::copy_button;
mod live;
mod reading;
use crate::context::{Library, Report, Subjects};
use crate::event::{Event, Link, link};
use crate::refresh::{self, Debounce};
use crate::store::{self, Snapshot, Sources};
use gpui::{prelude::*, *};
use std::time::{Duration, Instant};

// False Systems: paper around the work, ink behind the diagram.
const INK: u32 = 0x171715;
const PAPER: u32 = 0xf1ebdc;
const RULE: u32 = 0xb9b3a5;
const MUTED: u32 = 0x57594f;
const OXIDE: u32 = 0xc75b36;
const OCHRE: u32 = 0xd4aa4e;
const PATINA: u32 = 0x66766d;
const RUST: u32 = 0x8b3b22;
const SLEEVE: u32 = 0xf6f5f0;
const DISPLAY_FACE: &str = if cfg!(target_os = "linux") {
    "Geist"
} else {
    "Futura"
};
const LOCAL: &str = if cfg!(target_os = "linux") {
    "THIS PC"
} else {
    "THIS MAC"
};
const SHORTCUT: &str = if cfg!(target_os = "linux") {
    "Ctrl+"
} else {
    "⌘"
};
const APP_NAME: &str = "trans LEON express";

fn row() -> Div {
    div().flex().flex_row().items_center()
}
fn col() -> Div {
    div().flex().flex_col()
}
fn label(text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .font_family("Geist Mono")
        .text_size(px(11.))
        .text_color(rgb(color))
        .child(text.into())
}
fn icon_image() -> std::sync::Arc<RenderImage> {
    static ICON: std::sync::LazyLock<std::sync::Arc<RenderImage>> =
        std::sync::LazyLock::new(|| {
            let mut pixels = image::load_from_memory_with_format(
                include_bytes!("../packaging/icons/leon-64.png"),
                image::ImageFormat::Png,
            )
            .expect("embedded Leon icon must be a valid PNG")
            .into_rgba8();
            // GPUI render images are BGRA, while the PNG decoder produces RGBA.
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            std::sync::Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]))
        });
    ICON.clone()
}
fn app_icon(size: f32) -> Img {
    img(icon_image()).size(px(size)).flex_none()
}
fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}
fn tone(e: &Event) -> u32 {
    match e.status.as_str() {
        "failed" | "blocked" | "blocking" | "errored" => 0x9b2c18,
        "look" | "partial" | "proposed" => RUST,
        "started" | "traced" => INK,
        _ => 0x335743,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Live,
    Briefing,
    All,
    Work,
    Signals,
    Knowledge,
    Library,
}
impl Tab {
    fn shows(self, e: &Event) -> bool {
        match self {
            Self::All => true,
            Self::Signals => e.problem(),
            Self::Work => !e.work.is_empty() || !e.operation.is_empty(),
            Self::Knowledge => e.source == "ohjaa",
            Self::Live | Self::Briefing | Self::Library => false,
        }
    }
}

struct Leon<F = FocusHandle> {
    board: Option<live::Board>,
    drill: Option<live::Drill>,
    copied: Option<(Instant, &'static str)>,
    checks: live::Checks,
    brief: briefing::State,
    library: Library,
    map: bool,
    data: Snapshot,
    selected: Option<usize>,
    repo: Option<String>,
    tab: Tab,
    query: String,
    searching: bool,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
    show_gaps: bool,
    warnings: Vec<String>,
    zoom: f32,
    pan: Point<Pixels>,
    drag: Option<Point<Pixels>>,
    focus: F,
    scroll: ScrollHandle,
}

impl<F> Leon<F> {
    fn switch(&mut self, tab: Tab) {
        if tab == Tab::Briefing {
            if self.tab == Tab::Briefing {
                self.brief.express();
                return;
            }
            self.brief.refresh();
        }
        if self.tab == Tab::Briefing || matches!(tab, Tab::Live | Tab::Briefing) {
            self.searching = false;
            self.query.clear();
            self.repo = None;
            self.cutoff = None;
            self.warnings = self.data.warnings(None);
            self.map = false;
        }
        if tab == Tab::Library {
            let checkout = self
                .selected
                .map(|i| &self.data.events[i].repo)
                .or(self.repo.as_ref());
            if !matches!(self.tab, Tab::Library | Tab::Knowledge)
                && let Some(i) = self
                    .library
                    .checkouts
                    .iter()
                    .position(|(name, _)| Some(name) == checkout)
            {
                self.library.index = i;
            }
            self.library.invalidate();
        }
        if matches!(tab, Tab::Library | Tab::Knowledge)
            || matches!(self.tab, Tab::Library | Tab::Knowledge)
        {
            self.searching = false;
            self.query.clear();
        }
        self.tab = tab;
        self.reset_filter();
    }

    // Missing relationships affect connection counts, not the number of records read.
    fn partial_list(&self) -> bool {
        match &self.repo {
            _ if self.tab == Tab::Knowledge => self.data.incomplete.contains("Ohjaa home"),
            Some(repo) => self.data.incomplete.contains(repo),
            None => !self.data.incomplete.is_empty(),
        }
    }

    fn partial_links(&self) -> bool {
        !self.warnings.is_empty()
            && self.selected.is_some_and(|i| {
                if !self.data.events[i].work.is_empty() {
                    return true;
                }
                self.data
                    .partial_links(&self.data.events[i].repo, self.cutoff)
            })
    }

    fn connection_title(&self, n: usize) -> String {
        if self.partial_links() {
            return "CONNECTIONS  /  TOTAL UNKNOWN".into();
        }
        if n == 1 {
            "1 CONNECTION".into()
        } else {
            format!("{n} CONNECTIONS")
        }
    }

    fn visible(&self) -> Vec<usize> {
        self.data
            .events
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                (self.cutoff.is_none_or(|t| e.at <= t)
                    && self.tab.shows(e)
                    && (self.tab == Tab::Knowledge
                        || self.repo.as_ref().is_none_or(|r| *r == e.repo))
                    && (self.query.is_empty()
                        || e.matches(&self.query)
                        || self
                            .data
                            .titles
                            .get(&e.work)
                            .is_some_and(|s| s.to_lowercase().contains(&self.query))
                        || self
                            .data
                            .subjects
                            .get(e)
                            .is_some_and(|s| s.to_lowercase().contains(&self.query))))
                .then_some(i)
            })
            .collect()
    }
    fn neighbors(&self, index: usize) -> Vec<(usize, Link)> {
        let e = &self.data.events[index];
        let complete = !self.data.incomplete.contains(&e.repo);
        // Newest first: a later retry cannot change a historical parent.
        let start = self.data.history_start(self.cutoff);
        let history = &self.data.events[start..];
        let mut edges: Vec<_> = history
            .iter()
            .enumerate()
            .filter_map(|(i, other)| link(e, other, history, complete).map(|l| (start + i, l)))
            .collect();
        edges.sort_by_key(|(_, l)| matches!(l, Link::Shared(_)));
        edges
    }

    // Summarize the nearest check/review on the same files, never just a
    // common agent or work ID. Use the already time-bounded neighborhood.
    fn related_outcome(&self, index: usize, edges: &[(usize, Link)]) -> Option<String> {
        let event = &self.data.events[index];
        let counterpart = match event.kind.as_str() {
            "check.finished" => "review.verdict",
            "review.verdict" => "check.finished",
            _ => return None,
        };
        let other = edges
            .iter()
            .map(|(i, _)| &self.data.events[*i])
            .filter(|e| {
                e.repo == event.repo
                    && e.kind == counterpart
                    && !e.tree.is_empty()
                    && e.tree == event.tree
            })
            .min_by_key(|e| (e.at - event.at).abs())?;
        let when = match other.at.cmp(&event.at) {
            std::cmp::Ordering::Less => "Earlier",
            std::cmp::Ordering::Equal => "At the same time",
            std::cmp::Ordering::Greater => "Later",
        };
        let revision = if !event.commit.is_empty() && event.commit == other.commit {
            "the same commit"
        } else {
            "the same file snapshot"
        };
        Some(format!("{when} on {revision}: {}.", other.headline()))
    }

    fn select(&mut self, index: Option<usize>) {
        self.selected = index;
        self.pan = Point::default();
        self.zoom = 1.;
        self.drag = None;
        self.show_gaps = false;
    }
    fn reset_filter(&mut self) {
        self.scroll.set_offset(Point::default());
        let visible = self.visible();
        self.select(visible.first().copied());
    }
    fn refresh(&mut self, data: Snapshot) {
        let keep = self.selected.and_then(|i| {
            let old = &self.data.events[i];
            data.events
                .iter()
                .position(|e| e.repo == old.repo && e.id == old.id)
        });
        if self.data.events != data.events && !self.brief.show_linux {
            self.brief.open_row = None;
        }
        self.data = data;
        if let Some(board) = &mut self.board {
            board.combined.take();
        }
        if self
            .repo
            .as_ref()
            .is_some_and(|name| !self.data.repos.contains(name))
        {
            self.repo = None;
        }
        self.warnings = self.data.warnings(self.cutoff);
        if self.warnings.is_empty() {
            self.show_gaps = false;
        }
        if let Some(i) = keep.filter(|i| self.visible().contains(i)) {
            self.selected = Some(i);
        } else if self.selected.is_some() {
            // A background poll must never retarget Copy to a different record.
            self.select(None);
        }
    }
    fn step(&mut self, delta: isize) {
        let visible = self.visible();
        if visible.is_empty() {
            return;
        }
        let pos = visible.iter().position(|i| Some(*i) == self.selected);
        let next = pos.map_or(0, |p| p.saturating_add_signed(delta).min(visible.len() - 1));
        self.select(Some(visible[next]));
        self.scroll.scroll_to_item(next);
    }
    fn follow(&mut self, index: usize) {
        if self
            .repo
            .as_ref()
            .is_some_and(|r| *r != self.data.events[index].repo)
        {
            self.repo = None;
        }
        if self.tab != Tab::Knowledge || self.data.events[index].source != "ohjaa" {
            self.tab = Tab::All;
        }
        self.query.clear();
        self.searching = false;
        self.select(Some(index));
        if let Some(pos) = self.visible().iter().position(|i| *i == index) {
            self.scroll.scroll_to_item(pos);
        }
    }
    fn zoom(&mut self, factor: f32) {
        self.zoom = (self.zoom * factor).clamp(0.55, 1.8);
    }
    fn history(&mut self, back: bool) {
        let times = self.data.events.iter().map(|e| e.at);
        self.cutoff = match (self.cutoff, back) {
            (None, true) => self.selected.map(|i| self.data.events[i].at),
            (Some(now), true) => times.filter(|t| *t < now).max().or(Some(now)),
            (Some(now), false) => times.filter(|t| *t > now).min(),
            _ => None,
        };
        self.warnings = self.data.warnings(self.cutoff);
        self.reset_filter();
    }
}

impl Leon {
    fn key(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.modifiers.secondary() && k.key == "q" {
            cx.quit();
            return;
        }
        if k.modifiers.secondary() && k.key == "c" {
            self.copy_current(cx);
            return;
        }
        if k.modifiers.secondary() && k.key == "v" && self.searching {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.append_search(text.trim());
                cx.notify();
            }
            return;
        }
        if self.tab == Tab::Live && self.route_key(&k.key) {
            cx.notify();
            return;
        }
        if !self.searching && k.key == "l"
            || self.tab != Tab::Live
                && !self.searching
                && k.key == "escape"
                && self.query.is_empty()
                && !self.show_gaps
        {
            self.switch(Tab::Live);
            cx.notify();
            return;
        }
        if matches!(self.tab, Tab::Live | Tab::Briefing)
            && !matches!(k.key.as_str(), "b" | "1" | "2" | "3" | "4")
        {
            if k.modifiers.secondary() && k.key == "k" || k.key == "/" {
                self.switch(Tab::All);
            } else {
                return;
            }
        }
        if k.modifiers.secondary() && k.key == "k" || !self.searching && k.key == "/" {
            self.searching = true;
        } else if k.key == "escape" {
            self.searching = false;
            self.show_gaps = false;
            self.query.clear();
            self.reset_filter();
        } else if self.tab != Tab::Library && (k.key == "up" || k.key == "down") {
            self.step(if k.key == "up" { -1 } else { 1 });
        } else if self.searching {
            match k.key.as_str() {
                "enter" => self.searching = false,
                "backspace" => {
                    self.query.pop();
                    self.reset_filter();
                }
                _ if !k.modifiers.platform && !k.modifiers.control => {
                    if let Some(c) = &k.key_char {
                        self.append_search(c);
                    }
                }
                _ => (),
            }
        } else {
            match k.key.as_str() {
                "=" | "+" => self.zoom(1.15),
                "-" => self.zoom(0.87),
                "0" => self.select(self.selected),
                "left" if self.tab != Tab::Library => self.history(true),
                "right" if self.tab != Tab::Library => self.history(false),
                "b" | "1" | "2" | "3" | "4" => {
                    self.switch(match k.key.as_str() {
                        "b" => Tab::Briefing,
                        "1" => Tab::All,
                        "2" => Tab::Work,
                        "3" => Tab::Signals,
                        _ => Tab::Library,
                    });
                }
                _ => return,
            }
        }
        cx.notify();
    }
}

fn button(
    id: impl Into<ElementId>,
    caption: impl Into<SharedString>,
    active: bool,
    cx: &mut Context<Leon>,
    action: impl Fn(&mut Leon) + 'static,
) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(32.))
        .px_3()
        .flex_none()
        .cursor_pointer()
        .border_b_2()
        .border_color(if active {
            rgb(OXIDE).into()
        } else {
            transparent_black()
        })
        .hover(|s| s.bg(rgb(0xe4ddca)).border_color(rgb(INK)))
        .child(label(caption, if active { RUST } else { INK }))
        .on_click(cx.listener(move |this, _, _, cx| {
            action(this);
            cx.notify();
        }))
}

// Two lines of spaced type between the five rules of the record sleeve.
fn masthead() -> Div {
    let band = |word: &str, size: f32, lines: usize| {
        let rules = || {
            col()
                .gap(px(7.))
                .flex_1()
                .children((0..lines).map(|_| div().h(px(1.)).bg(rgb(0x83837e))))
        };
        let lettering = word
            .chars()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        row()
            .gap_4()
            .child(rules())
            .child(
                div()
                    .font_family(DISPLAY_FACE)
                    .text_size(px(size))
                    .line_height(px(size + 6.))
                    .child(lettering),
            )
            .child(rules())
    };
    col()
        .mx_8()
        .pt_4()
        .pb_3()
        .flex_none()
        .child(band("FALSE SYSTEMS", 18., 2))
        .child(band(APP_NAME, 29., 3))
}

impl Leon {
    fn top(&self, cx: &mut Context<Self>) -> Div {
        let partial = !self.warnings.is_empty();
        let badge = if partial {
            format!("! PARTIAL / {}", self.warnings.len())
        } else {
            "LOCAL".into()
        };
        let mut head = if self.tab == Tab::Briefing {
            row()
                .mx_8()
                .justify_center()
                .gap_4()
                .flex_none()
                .border_y_1()
                .border_color(rgb(INK))
        } else {
            row()
                .h(px(64.))
                .px_4()
                .gap_1()
                .border_b_1()
                .border_color(rgb(INK))
                .flex_none()
                .child(div().size(px(14.)).rounded_full().bg(rgb(0xd64016)))
                .child(
                    div()
                        .mr_3()
                        .font_family(DISPLAY_FACE)
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(INK))
                        .child(APP_NAME),
                )
        };
        for (id, name, tab) in [
            ("live", "←  NOW", Tab::Live),
            ("briefing", "EXPRESS", Tab::Briefing),
            ("all", "01  TIMELINE", Tab::All),
            ("work", "02  WORK", Tab::Work),
            ("alerts", "03  SIGNALS", Tab::Signals),
            ("know", "04  KNOWLEDGE", Tab::Library),
        ] {
            head = head.child(button(
                id,
                name,
                self.tab == tab || (tab == Tab::Library && self.tab == Tab::Knowledge),
                cx,
                move |s| {
                    s.switch(tab);
                },
            ));
        }
        if self.tab == Tab::Briefing {
            return col().flex_none().child(masthead()).child(head);
        }
        head = head.child(div().flex_1());
        if self.tab == Tab::Library {
            head = head.child(label("OHJAA  /  CURRENT", MUTED));
        } else if partial {
            head = head.child(button("gaps", badge, self.show_gaps, cx, |s| {
                s.show_gaps = !s.show_gaps
            }));
        } else {
            head = head.child(label("●  LOCAL", MUTED));
        }
        head.child(div().ml_3()).child(button(
            "search",
            format!("{SHORTCUT}K   FIND"),
            self.searching,
            cx,
            |s| s.searching = !s.searching,
        ))
    }

    fn list(&self, cx: &mut Context<Self>) -> Div {
        let visible = self.visible();
        let mut list = col()
            .id("timeline")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .flex_1()
            .min_h_0();
        for &i in &visible {
            let e = &self.data.events[i];
            let selected = self.selected == Some(i);
            list = list.child(
                col()
                    .id(("item", i))
                    .px_3()
                    .py_2()
                    .gap_1()
                    .flex_none()
                    .cursor_pointer()
                    .border_l_2()
                    .border_color(rgb(if selected { OXIDE } else { PAPER }))
                    .bg(rgb(if selected { 0xe7d8bb } else { PAPER }))
                    .hover(|s| s.bg(rgb(0xe4ddca)))
                    .child(
                        row()
                            .justify_between()
                            .child(
                                label(e.repo.clone(), if selected { RUST } else { MUTED })
                                    .truncate(),
                            )
                            .child(
                                label(e.at.format("%d %b  %H:%M:%S").to_string(), MUTED)
                                    .flex_none(),
                            ),
                    )
                    .child(
                        row()
                            .gap_2()
                            .child(title(e.name()))
                            .child(label(e.status.to_uppercase(), tone(e))),
                    )
                    .child(
                        label(
                            self.data
                                .subjects
                                .get(e)
                                .map(str::to_owned)
                                .unwrap_or_else(|| e.summary()),
                            MUTED,
                        )
                        .truncate(),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.select(Some(i));
                        s.searching = false;
                        cx.notify();
                    })),
            );
        }
        if visible.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .child(if !self.partial_list() {
                        "No matching events"
                    } else {
                        "No matching records available. Check partial coverage."
                    })
                    .text_color(rgb(MUTED)),
            );
        }
        let query = if self.searching {
            format!("{}▏", self.query)
        } else if !self.query.is_empty() {
            self.query.clone()
        } else if visible.is_empty() && self.partial_list() {
            "01  /  PARTIAL   ·   UTC".into()
        } else {
            format!(
                "01  /  {}{} EVENTS   ·   UTC",
                if self.partial_list() { "≥ " } else { "" },
                visible.len()
            )
        };
        col()
            .w(px(286.))
            .h_full()
            .bg(rgb(PAPER))
            .border_r_1()
            .border_color(rgb(RULE))
            .child(
                row()
                    .px_3()
                    .h(px(42.))
                    .flex_none()
                    .border_b_1()
                    .border_color(rgb(RULE))
                    .child(label(query, if self.searching { RUST } else { MUTED }).truncate()),
            )
            .child(list)
    }

    fn inspector(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = col()
            .w(px(272.))
            .h_full()
            .bg(rgb(PAPER))
            .border_l_1()
            .border_color(rgb(RULE));
        panel = panel.child(
            row()
                .h(px(42.))
                .px_3()
                .flex_none()
                .border_b_1()
                .border_color(rgb(RULE))
                .child(label("03  /  THE RECORD", MUTED).flex_1())
                .when(self.selected.is_some(), |r| {
                    r.child(copy_button("COPY", self.copied, cx))
                }),
        );
        let Some(i) = self.selected else { return panel };
        let e = &self.data.events[i];
        let mut info = col()
            .id("inspect")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .p_3()
            .gap_3()
            .child(
                div()
                    .text_size(px(23.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(tone(e)))
                    .child(e.status.to_uppercase()),
            )
            .child(title(e.kind.clone()))
            .child(label(
                e.at.format("%Y-%m-%d  %H:%M:%S UTC").to_string(),
                MUTED,
            ));
        for (name, value) in clipboard::fields(e) {
            if value.is_empty() {
                continue;
            }
            let full = value.clone();
            let mut field = col()
                .id(name)
                .gap_1()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0xe4ddca)))
                .child(
                    row()
                        .justify_between()
                        .child(label(name, MUTED))
                        .child(label("COPY", RUST)),
                )
                .on_click(cx.listener(move |v, _, _, cx| v.write_copy(full.clone(), cx)));
            let chars: Vec<_> = value.chars().collect();
            for chunk in chars.chunks(31) {
                field = field.child(label(chunk.iter().collect::<String>(), INK));
            }
            info = info.child(field.flex_none());
        }
        let edges = self.neighbors(i);
        info = info.child(label(self.connection_title(edges.len()), RUST));
        for (j, l) in edges {
            let other = &self.data.events[j];
            info = info.child(button(
                ("inspect-link", j),
                format!("{}  /  {}  /  {}", other.repo, l.label(), other.status),
                false,
                cx,
                move |s| s.follow(j),
            ));
        }
        panel.child(info)
    }

    fn graph(&self, w: f32, h: f32, cx: &mut Context<Self>) -> Div {
        let mut area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(INK))
            .text_color(rgb(PAPER));
        if self.show_gaps {
            return area.child(
                col()
                    .id("coverage")
                    .size_full()
                    .overflow_y_scroll()
                    .p_5()
                    .gap_3()
                    .child(title("Source warnings"))
                    .children(self.warnings.iter().map(|g| label(g.clone(), OCHRE))),
            );
        }
        let Some(i) = self.selected else {
            if !self.visible().is_empty() {
                return area.child(div().p_6().child("Select a record to see its details."));
            }
            let message = match self.tab {
                Tab::Work => "No events with recorded work IDs.",
                Tab::Knowledge | Tab::Library => {
                    "No matching proposals or acceptances in this history. Current shows the knowledge that applies now."
                }
                Tab::Signals => "No matching failures or review concerns in retained events.",
                Tab::All | Tab::Briefing | Tab::Live => {
                    "No events here. Select another repository or clear search with Esc."
                }
            };
            return area.child(div().p_6().text_color(rgb(PAPER)).child(message));
        };
        let neighbors = self.neighbors(i);
        if !self.map {
            return area.child(self.story(i, neighbors, cx));
        }
        let z = self.zoom;
        let x = w * 0.5 + f32::from(self.pan.x);
        let y = h * 0.5 + f32::from(self.pan.y);
        let wide = if neighbors.is_empty() {
            0.
        } else {
            (w * 0.245).clamp(128., 188.) * z
        };
        let nw = 212. * z;
        let nh = 106. * z;
        let mut nodes = vec![(i, x - wide, y, "SELECTED")];
        let mut lines = vec![];
        for (n, &(j, l)) in neighbors.iter().enumerate() {
            let ty = y + (n as f32 - (neighbors.len() - 1) as f32 * 0.5) * 134. * z;
            nodes.push((j, x + wide, ty, l.label()));
            lines.push((ty, matches!(l, Link::Shared(_))));
        }
        area = area.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
                    for col in 0..(w / 28.) as i32 + 1 {
                        for r in 0..(h / 28.) as i32 + 1 {
                            window.paint_quad(fill(
                                Bounds::new(
                                    at(28. * col as f32, 28. * r as f32),
                                    size(px(1.5), px(1.5)),
                                ),
                                rgb(0x393932),
                            ));
                        }
                    }
                    for (ty, shared) in lines {
                        let mut path = PathBuilder::stroke(px(1.6));
                        if shared {
                            path = path.dash_array(&[px(5.), px(4.)]);
                        }
                        path.move_to(at(x - wide + nw / 2., y));
                        path.cubic_bezier_to(at(x + wide - nw / 2., ty), at(x, y), at(x, ty));
                        if let Ok(p) = path.build() {
                            window.paint_path(p, rgb(if shared { RULE } else { OCHRE }));
                        }
                    }
                },
            )
            .absolute()
            .size_full(),
        );
        for (j, nx, ny, reason) in nodes {
            let e = &self.data.events[j];
            let selected = j == i;
            let accent = if selected { OXIDE } else { PATINA };
            let text = |s: String, color| label(s, color).text_size(px(11. * z)).truncate();
            area = area.child(
                col()
                    .id(("node", j))
                    .absolute()
                    .left(px(nx - nw / 2.))
                    .top(px(ny - nh / 2.))
                    .w(px(nw))
                    .h(px(nh))
                    .overflow_hidden()
                    .justify_between()
                    .p(px(12. * z))
                    .bg(rgb(INK))
                    .border_1()
                    .border_color(rgb(accent))
                    .hover(|s| s.border_color(rgb(PAPER)))
                    .cursor_pointer()
                    .child(
                        row()
                            .justify_between()
                            .child(text(reason.into(), if selected { OCHRE } else { RULE }))
                            .child(text(e.at.format("%H:%M:%S").to_string(), RULE)),
                    )
                    .child(
                        row()
                            .gap_2()
                            .child(div().size(px(12. * z)).rounded_full().bg(rgb(if selected {
                                OXIDE
                            } else {
                                OCHRE
                            })))
                            .child(title(e.name()).text_size(px(16. * z))),
                    )
                    .child(text(
                        self.data
                            .subjects
                            .get(e)
                            .map(str::to_owned)
                            .unwrap_or_else(|| e.summary()),
                        RULE,
                    ))
                    .child(text(
                        format!(
                            "● {}   {}",
                            e.status.to_uppercase(),
                            e.source.to_uppercase()
                        ),
                        if e.problem() { 0xff9269 } else { OCHRE },
                    ))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.follow(j);
                        cx.notify();
                    })),
            );
        }
        if neighbors.is_empty() {
            area = area.child(
                label(
                    if !self.partial_links() {
                        "No recorded connections in this window"
                    } else {
                        "Incomplete connection history"
                    },
                    RULE,
                )
                .absolute()
                .left(px(x - 129.))
                .top(px(y + nh / 2. + 18.)),
            );
        }
        area.on_scroll_wheel(cx.listener(|s, e: &ScrollWheelEvent, _, cx| {
            let delta = e.delta.pixel_delta(px(22.));
            if e.modifiers.secondary() {
                s.zoom((f32::from(delta.y) * 0.01).exp())
            } else {
                s.pan += delta;
            }
            cx.notify();
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|s, e: &MouseDownEvent, _, _| s.drag = Some(e.position)),
        )
        .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
            if e.pressed_button == Some(MouseButton::Left) {
                if let Some(last) = s.drag {
                    s.pan += e.position - last;
                    s.drag = Some(e.position);
                    cx.notify();
                }
            } else {
                s.drag = None;
            }
        }))
    }
}

// Some Wayland compositors (including GNOME) draw no title bar at all.
// Let the compositor handle moving and resizing, including on tiled desktops.
const BAR_HEIGHT: f32 = 30.;
fn window_bar(window: &Window) -> Div {
    let controls = window.window_controls();
    let control = |name: &'static str| {
        row()
            .id(name)
            .h_full()
            .px_3()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(RUST)))
            .child(label(name, PAPER))
    };
    row()
        .h(px(BAR_HEIGHT))
        .flex_none()
        .bg(rgb(INK))
        .child(
            row()
                .h_full()
                .flex_1()
                .px_4()
                .gap_2()
                .child(app_icon(22.))
                .child(label(APP_NAME, PAPER))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                .on_mouse_down(MouseButton::Right, |e, window, _| {
                    window.show_window_menu(e.position)
                }),
        )
        .when(controls.minimize, |bar| {
            bar.child(control("MINIMIZE").on_click(|_, w, _| w.minimize_window()))
        })
        .when(controls.maximize, |bar| {
            bar.child(
                control(if window.is_maximized() {
                    "RESTORE"
                } else {
                    "MAXIMIZE"
                })
                .on_click(|_, w, _| w.zoom_window()),
            )
        })
        .child(control("CLOSE").on_click(|_, w, _| w.remove_window()))
        .when(!window.is_maximized(), |bar| {
            bar.child(
                row()
                    .h_full()
                    .px_2()
                    .cursor(CursorStyle::ResizeUpRightDownLeft)
                    .child(label("↗", OCHRE))
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        window.start_window_resize(ResizeEdge::TopRight)
                    }),
            )
        })
}

impl Render for Leon {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let client_bar = cfg!(target_os = "linux")
            && !window.is_fullscreen()
            && matches!(window.window_decorations(), Decorations::Client { .. });
        let page = col()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .bg(rgb(if matches!(self.tab, Tab::Briefing | Tab::Live) {
                SLEEVE
            } else {
                PAPER
            }))
            .font_family("Geist")
            .text_color(rgb(INK))
            .text_size(px(13.))
            .when(client_bar, |page| page.child(window_bar(window)));
        if self.tab == Tab::Live {
            return page.child(self.live(cx));
        }
        let page = page.child(self.top(cx));
        if self.tab == Tab::Briefing {
            return page.child(self.briefing(cx));
        }
        if self.tab == Tab::Library {
            return page.child(self.knowledge(cx));
        }
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width) - 558.;
        let height = f32::from(viewport.height) - 202. - if client_bar { BAR_HEIGHT } else { 0. };
        let mut filter = row()
            .id("repos")
            .overflow_x_scroll()
            .gap_1()
            .h(px(46.))
            .flex_none()
            .px_3()
            .border_b_1()
            .border_color(rgb(RULE))
            .child(button("allrepos", "ALL", self.repo.is_none(), cx, |s| {
                s.repo = None;
                s.reset_filter();
            }));
        for (i, name) in self.data.repos.iter().enumerate() {
            let name = name.clone();
            filter = filter.child(button(
                ("repo", i),
                name.clone(),
                self.repo.as_ref() == Some(&name),
                cx,
                move |s| {
                    s.repo = Some(name.clone());
                    s.reset_filter();
                },
            ));
        }
        if self.tab == Tab::Knowledge {
            filter = self
                .knowledge_tabs(cx)
                .child(label("OHJAA HOME  /  RETAINED EVENTS", MUTED));
        }
        let mut tools = row()
            .h(px(46.))
            .flex_none()
            .px_3()
            .gap_1()
            .child(button(
                "story",
                "02  /  WHAT HAPPENED",
                !self.map,
                cx,
                |s| {
                    s.map = false;
                    s.show_gaps = false;
                },
            ))
            .child(button("map", "MAP", self.map, cx, |s| {
                s.map = true;
                s.show_gaps = false;
            }))
            .child(div().flex_1());
        if self.map {
            tools = tools
                .child(button("minus", "−", false, cx, |s| s.zoom(0.85)))
                .child(button(
                    "reset",
                    format!("{:.0}%", self.zoom * 100.),
                    false,
                    cx,
                    |s| s.select(s.selected),
                ))
                .child(button("plus", "+", false, cx, |s| s.zoom(1.15)));
        }
        let graph = col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(tools)
            .child(self.graph(width, height, cx));
        let body = row()
            .flex_1()
            .min_h_0()
            .child(self.list(cx))
            .child(graph)
            .child(self.inspector(cx));
        let stamp = self
            .cutoff
            .map(|t| t.format("AS OF  %d %b %Y  %H:%M:%S UTC").to_string())
            .unwrap_or("RETAINED HISTORY".to_string());
        let foot = row()
            .h(px(46.))
            .flex_none()
            .px_3()
            .gap_2()
            .border_t_1()
            .border_color(rgb(RULE))
            .child(button("back", "←", false, cx, |s| s.history(true)))
            .child(label(stamp, INK))
            .child(button("next", "→", false, cx, |s| s.history(false)))
            .child(button("live", "LIVE", self.cutoff.is_none(), cx, |s| {
                s.cutoff = None;
                s.warnings = s.data.warnings(None);
                s.reset_filter();
            }))
            .child(div().flex_1())
            .child(label(
                if self.map {
                    "━━  RECORDED PARENT     ┄┄  SHARED ID"
                } else {
                    "SELECT A RELATED EVENT TO FOLLOW IT"
                },
                MUTED,
            ))
            .child(div().flex_1())
            .child(label("↑ ↓  STEP    0  CENTER    ESC  CLEAR", MUTED));
        page.child(filter).child(body).child(foot)
    }
}

pub fn open(
    data: Snapshot,
    sources: Sources,
    mut db: rusqlite::Connection,
    workspace: Option<std::path::PathBuf>,
) {
    Application::new().run(move |cx| {
        crate::fonts::load(cx.text_system());
        let bounds = Bounds::centered(None, size(px(1360.), px(830.)), cx);
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.open_window(
            WindowOptions {
                #[cfg(target_os = "linux")]
                app_id: Some("leon".into()),
                #[cfg(target_os = "linux")]
                window_decorations: (gpui::guess_compositor() == "Wayland")
                    .then_some(WindowDecorations::Client),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1120.), px(600.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(APP_NAME.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                // GPUI's app-level activation is a no-op on Linux. Without
                // window activation, X11 can wait for input to paint a frame.
                #[cfg(target_os = "linux")]
                window.activate_window();
                cx.new(move |cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus);
                    let view = Leon {
                        board: None,
                        drill: None,
                        copied: None,
                        checks: Default::default(),
                        brief: Default::default(),
                        library: Library {
                            checkouts: sources.checkouts(),
                            ..Default::default()
                        },
                        map: false,
                        warnings: data.warnings(None),
                        data,
                        selected: None,
                        repo: None,
                        tab: Tab::Live,
                        query: String::new(),
                        searching: false,
                        cutoff: None,
                        show_gaps: false,
                        zoom: 1.,
                        pan: Point::default(),
                        drag: None,
                        focus,
                        scroll: ScrollHandle::new(),
                    };
                    let paths = sources.checkouts();
                    let board_sources = sources.clone();
                    cx.spawn(async move |weak, cx| {
                        let mut watch = refresh::Watch::new(refresh::board_targets(
                            &board_sources,
                            workspace.as_deref(),
                        ));
                        let mut debounce =
                            Debounce::new(Duration::from_secs(5), Duration::from_millis(100));
                        let mut last_process: Option<Result<live::ProcessSample, String>> = None;
                        let mut last_process_at: Option<Instant> = None;
                        let mut last_activity_paint: Option<Instant> = None;
                        // The first debounced read installs the board and derives
                        // this gate from its actual rows; never sample an initial void.
                        let mut board_active = false;
                        loop {
                            let now = Instant::now();
                            if watch.take() {
                                debounce.mark(now);
                            }
                            if board_active
                                && last_process_at.is_none_or(|at| {
                                    now.saturating_duration_since(at) >= Duration::from_millis(200)
                                })
                            {
                                let sampled = cx
                                    .background_executor()
                                    .spawn(async { live::process_sample() })
                                    .await
                                    .map_err(|error| error.to_string());
                                let mut session_changed = false;
                                let mut activity_changed = false;
                                match (last_process.as_ref(), &sampled) {
                                    (Some(Ok(last)), Ok(current)) => {
                                        session_changed = !last.sessions_match(current);
                                        activity_changed = !last.activity_match(current);
                                    }
                                    (Some(last), current) if last != current => {
                                        session_changed = true;
                                    }
                                    _ => {}
                                }
                                if session_changed {
                                    debounce.mark(Instant::now());
                                }
                                if let Err(error) = &sampled {
                                    let error = format!("Running tools unavailable: {error}");
                                    if weak
                                        .update(cx, move |v: &mut Leon, cx| {
                                            if let Some(board) = &mut v.board
                                                && board.fail_process(error)
                                                && v.tab == Tab::Live
                                            {
                                                cx.notify();
                                            }
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                if let Ok(current) = &sampled {
                                    let applied = current.clone();
                                    let observed_at = Instant::now();
                                    let observed_unix = chrono::DateTime::<chrono::Utc>::from(
                                        std::time::SystemTime::now(),
                                    )
                                    .timestamp();
                                    let paint = activity_changed
                                        || last_activity_paint.is_none_or(|at| {
                                            observed_at.saturating_duration_since(at)
                                                >= Duration::from_secs(1)
                                        });
                                    if weak
                                        .update(cx, move |v: &mut Leon, cx| {
                                            let previous = v.board.clone();
                                            if let Some(mut board) = v.board.take() {
                                                let recovered = live::observe_process_sample(
                                                    &mut board,
                                                    previous.as_ref(),
                                                    &applied,
                                                    observed_unix,
                                                );
                                                v.board = Some(board);
                                                if v.tab == Tab::Live && (paint || recovered) {
                                                    cx.notify();
                                                }
                                            }
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                    if paint {
                                        last_activity_paint = Some(observed_at);
                                    }
                                }
                                last_process = Some(sampled);
                                last_process_at = Some(Instant::now());
                            }
                            if debounce.due(Instant::now()) {
                                let read_paths = paths.clone();
                                let read_workspace = workspace.clone();
                                let mut board = cx
                                    .background_executor()
                                    .spawn(async move {
                                        live::Board::read(&read_paths, read_workspace.as_deref())
                                    })
                                    .await;
                                board_active = board.has_rows();
                                if !board_active {
                                    // No sampler will run to advance an old activity
                                    // history while the board is empty. Start fresh
                                    // if a row appears later instead of showing stale state.
                                    last_process = None;
                                    last_process_at = None;
                                    last_activity_paint = None;
                                }
                                watch.reconcile(refresh::board_targets(
                                    &board_sources,
                                    workspace.as_deref(),
                                ));
                                board.extend_gaps(watch.warnings().iter().cloned());
                                if weak
                                    .update(cx, |v: &mut Leon, cx| {
                                        board.observe(
                                            v.board.as_ref(),
                                            chrono::DateTime::<chrono::Utc>::from(
                                                std::time::SystemTime::now(),
                                            )
                                            .timestamp(),
                                        );
                                        v.board = Some(board);
                                        if v.tab == Tab::Live {
                                            cx.notify();
                                        }
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                                debounce.complete(Instant::now());
                            }
                            Timer::after(Duration::from_millis(50)).await;
                        }
                    })
                    .detach();
                    cx.spawn(async move |weak, cx| {
                        let mut sources = sources;
                        let mut previous: Option<(Snapshot, Instant)> = None;
                        let mut watch = refresh::Watch::new(refresh::event_targets(&sources));
                        let mut debounce =
                            Debounce::new(Duration::from_secs(2), Duration::from_millis(50));
                        loop {
                            let now = Instant::now();
                            if watch.take() {
                                debounce.mark(now);
                            }
                            if debounce.due(Instant::now()) {
                                let result = cx
                                    .background_executor()
                                    .spawn(async move {
                                        let mut fresh = sources.read();
                                        if let Err(e) = store::sync(&mut db, &mut fresh) {
                                            fresh.gaps.push(format!("Index unavailable: {e}"));
                                        }
                                        let (subjects, read_at) = match previous {
                                            Some((last, at))
                                                if last.can_reuse_titles(
                                                    &fresh.events,
                                                    at.elapsed(),
                                                ) =>
                                            {
                                                (last.subjects, at)
                                            }
                                            _ => (
                                                Subjects::read(&sources.checkouts(), &fresh.events),
                                                Instant::now(),
                                            ),
                                        };
                                        fresh.subjects = subjects;
                                        (sources, db, fresh, read_at)
                                    })
                                    .await;
                                let (next_sources, next_db, mut fresh, read_at) = result;
                                sources = next_sources;
                                db = next_db;
                                watch.reconcile(refresh::event_targets(&sources));
                                fresh.gaps.extend(watch.warnings().iter().cloned());
                                if weak
                                    .update(cx, |v: &mut Leon, cx| {
                                        if v.data != fresh {
                                            v.refresh(fresh.clone());
                                            cx.notify();
                                        }
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                                previous = Some((fresh, read_at));
                                debounce.complete(Instant::now());
                            }
                            Timer::after(Duration::from_millis(50)).await;
                        }
                    })
                    .detach();
                    view
                })
            },
        )
        .expect("open Leon window");
        #[cfg(target_os = "macos")]
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::{Event, Leon, Link, Point, ScrollHandle, Snapshot, Tab};
    pub(super) fn view() -> Leon<()> {
        Leon {
            board: None,
            drill: None,
            copied: None,
            checks: Default::default(),
            brief: Default::default(),
            library: Default::default(),
            map: false,
            data: Snapshot {
                events: crate::tests::chain(),
                ..Default::default()
            },
            selected: Some(1),
            repo: None,
            tab: Tab::All,
            query: String::new(),
            searching: false,
            cutoff: None,
            show_gaps: false,
            warnings: vec![],
            zoom: 1.,
            pan: Point::default(),
            drag: None,
            focus: (),
            scroll: ScrollHandle::new(),
        }
    }

    #[test]
    fn copying_a_record_preserves_ids_for_find() {
        let mut v = view();
        let id = "Ab12".repeat(16);
        v.data.events[1].parent = id.clone();
        assert!(v.copy_text().unwrap().contains(&format!("PARENT ID: {id}")));
        v.append_search(format!(" {id}\n").trim());
        assert_eq!(v.visible(), vec![1]);
        v.append_search(&"É".repeat(200));
        assert_eq!(v.query.chars().count(), 128);
        v.tab = Tab::Briefing;
        assert!(v.copy_text().is_none());
    }

    #[test]
    fn now_does_not_keep_focus_in_a_hidden_history_search() {
        let mut v = view();
        v.searching = true;
        v.query = "check".into();
        v.switch(Tab::Live);
        assert!(!v.searching);
        assert!(v.query.is_empty());
    }

    #[test]
    fn summary_does_not_infer_review_from_session_or_future_event() {
        let mut v = view();
        let mut review = v.data.events[1].clone();
        review.kind = "review.verdict".into();
        review.status = "look".into();
        review.id = "review-1".into();
        review.at += chrono::Duration::seconds(1);
        review.parent.clear();
        v.data.events.insert(0, review);
        let summary = |v: &Leon<()>| v.related_outcome(2, &v.neighbors(2));
        assert!(
            summary(&v)
                .unwrap()
                .contains("Later on the same file snapshot")
        );
        v.cutoff = Some(v.data.events[2].at);
        assert!(summary(&v).is_none());
        v.cutoff = None;
        v.data.events[0].tree = "e".repeat(40);
        assert!(summary(&v).is_none());
    }

    #[test]
    fn knowledge_opens_on_selected_checkout_and_history_remains_machine_wide() {
        let mut v = view();
        v.library.checkouts = vec![
            ("beta".into(), "beta".into()),
            ("alpha".into(), "alpha".into()),
        ];
        v.switch(Tab::Library);
        assert_eq!(v.library.index, 1);
        v.repo = Some("beta".into());
        v.data.events.push(Event {
            repo: "Ohjaa home".into(),
            source: "ohjaa".into(),
            ..Default::default()
        });
        v.switch(Tab::Knowledge);
        assert_eq!(v.visible(), vec![3]);
        v.switch(Tab::Library);
        assert_eq!(v.library.index, 1);
    }

    #[test]
    fn history_uses_only_events_at_the_cutoff() {
        let mut v = view();
        let now = v.data.events[0].at;
        let duplicate = Event {
            id: "later".into(),
            at: now + chrono::Duration::seconds(1),
            ..v.data.events[1].clone()
        };
        v.data.events.insert(0, duplicate);
        v.refresh(v.data.clone());
        assert_eq!(v.warnings.len(), 1);
        assert!(!v.neighbors(3).contains(&(2, Link::Parent)));
        assert!(v.partial_links());
        v.history(true);
        assert_eq!(v.cutoff, Some(now));
        assert!(v.neighbors(3).contains(&(2, Link::Parent)));
        assert!(!v.partial_links());
        assert!(v.warnings.is_empty());
        v.history(false);
        assert_eq!(v.warnings.len(), 1);
    }

    #[test]
    fn refresh_never_copies_a_replacement_for_an_evicted_event() {
        let mut v = view();
        let mut changed = v.data.clone();
        changed.events.remove(1);
        v.refresh(changed.clone());
        v.refresh(changed);
        assert!(v.copy_text().is_none());
        v.step(1);
        assert_eq!(v.selected, Some(0));
    }

    #[test]
    fn changes_reapply_the_filter_to_selection() {
        let mut v = view();
        v.tab = Tab::Signals;
        let mut changed = v.data.clone();
        changed.events[1].status = "passed".into();
        v.refresh(changed);
        assert_eq!(v.selected, None);
    }

    #[test]
    fn unrelated_checkout_does_not_hide_counts() {
        let mut v = view();
        v.data.incomplete.insert("beta".into());
        v.data.gaps.push("beta: missing file".into());
        v.refresh(v.data.clone());
        assert_eq!(v.connection_title(2), "2 CONNECTIONS");
        assert!(v.partial_list());
        v.repo = Some("alpha".into());
        assert!(!v.partial_list());
        v.repo = Some("beta".into());
        assert!(v.partial_list());
    }

    #[test]
    fn incomplete_inspector_never_counts_hidden_links() {
        let mut v = view();
        v.data.incomplete.insert("alpha".into());
        v.data.gaps.push("missing file".into());
        v.refresh(v.data.clone());
        for n in [0, 2] {
            assert!(v.connection_title(n).contains("UNKNOWN"));
        }
    }

    #[test]
    fn disappearing_checkout_removes_its_filter() {
        let mut v = view();
        v.repo = Some("gone".into());
        v.refresh(v.data.clone());
        assert_eq!(v.repo, None);
        assert_eq!(v.visible().len(), 3);
    }

    #[test]
    fn recovered_coverage_reveals_graph() {
        let mut v = view();
        v.show_gaps = true;
        v.refresh(v.data.clone());
        assert!(!v.show_gaps);
    }

    #[test]
    fn titlebar_icon_is_decoded_before_rendering() {
        let icon = super::icon_image();
        let bytes = icon.as_bytes(0).expect("title-bar icon frame");
        assert_eq!(bytes.len(), 64 * 64 * 4);
        let pixels = bytes.as_chunks::<4>().0;
        assert!(pixels.iter().any(|pixel| pixel[3] != 0));
        assert!(
            pixels
                .iter()
                .any(|pixel| pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0)
        );
    }
}
