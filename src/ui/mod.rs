// SPDX-License-Identifier: MIT
// Copyright (c) 2026 singularity098

//! The plugin window: baseview + femtovg (OpenGL).
//!
//! It draws only when something changed: a 30 Hz timer checks one atomic counter for new hits,
//! and mouse movement redraws only when what's under the mouse changes.

mod kit;
mod lunar_magma;
mod pages;
pub mod theme;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use baseview::gl::{GlConfig, GlContext};
use baseview::{
    Event, EventStatus, HandlerError, MouseButton, MouseCursor, MouseEvent, ScrollDelta, TimerHandle,
    WindowContext, WindowHandler, WindowSettings, WindowSize,
};
use femtovg::renderer::OpenGl;
use femtovg::{Align, Baseline, Canvas, Color, FontId, Paint, Path};
use keyboard_types::{Key, KeyState, NamedKey};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle, XlibWindowHandle};

use crate::kit::{Kind, Kit, RETRIGGER_CHOICES};
use crate::session::{Cheer, Shared, Snapshot};
use crate::update;
use crate::stats::{self, History, Query, Span, Stats};
use theme::{commas, WithAlpha, HEIGHT, WIDTH};

#[derive(Clone, Default)]
pub struct Options {
    /// Save a PNG of the first frame here, then exit (for the preview tool).
    pub screenshot: Option<PathBuf>,
    /// Open on the stats view (for the preview tool).
    pub start_in_stats: bool,
    /// Open on the drums view (for the preview tool).
    pub start_in_kit: bool,
    /// Open with the About box shown (for the preview tool).
    pub start_in_about: bool,
    /// The stats page to open on, by name: history, rhythm, kit (preview tool).
    pub page: Option<String>,
    /// The range the stats open on, by name: day, week, month, year, all (preview tool).
    pub span: Option<String>,
    /// The profile whose stats to show, if not the one that's recording (preview tool).
    pub stats_of: Option<String>,
    /// Remember the window's size with the instance whenever it changes, at this content scale. For
    /// hosts that resize the window without telling the plugin (LV2).
    pub remember_size: Option<f32>,
}

/// Window settings to try, best first: multisampled, then plain (some drivers and virtual displays
/// have no multisampled configs).
pub fn window_settings(w: u32, h: u32) -> Vec<WindowSettings> {
    let base = WindowSettings::new()
        .with_title("Modometer")
        .with_size(baseview::dpi::PhysicalSize::new(w, h))
        .with_resizable(true);
    [Some(4), None]
        .into_iter()
        .flat_map(|samples| {
            [true, false].into_iter().map(move |srgb| GlConfig { samples, srgb, ..GlConfig::default() })
        })
        .map(|gl| base.clone().with_gl_config(gl))
        .collect()
}

/// The host's X11 window, to embed the editor in.
pub struct Parent(pub u64);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::Xlib(XlibWindowHandle::new(self.0 as _));
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    fn contains(&self, (px, py): (f32, f32)) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, PartialEq, Debug)]
enum Action {
    OpenProfiles,
    CloseOverlay,
    SelectProfile(String),
    /// Show a profile's stats, whichever profile is recording.
    ViewProfile(String),
    NewProfile,
    CreateProfile,
    /// The new profile's kind: audio (true) or MIDI.
    NewProfileAudio(bool),
    Field,
    ShowStats,
    ShowCounter,
    Span(Span),
    Prev,
    Next,
    Page(Page),
    TempoSource(TempoSource),
    TogglePedal,
    /// Show the day, week, month or year with this date in it (a click on the calendar).
    Show(Span, NaiveDate),
    ShowKit,
    Learn,
    /// Open the naming dialog for a note.
    PickNote(u8),
    Preset(&'static str),
    SaveDrum,
    RemoveDrum(u8),
    Retrigger(i32),
    /// What Modometer is, and who makes it.
    ShowAbout,
    ToggleUpdates,
    /// The update channel: development builds (true) or releases.
    UpdateChannel(bool),
    OpenUpdate,
    DismissUpdate,
    /// Check Now: asks at once.
    CheckUpdate,
    /// Swallows clicks on a panel.
    None,
}

#[derive(PartialEq)]
enum View {
    Counter,
    Stats,
    Kit,
}

/// The stats view's pages.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    /// When and how much: the calendar, when you play, and the range in review.
    History,
    Rhythm,
    /// Kit for a drum kit, Keys for anything else.
    Kit,
}

/// Which tempo the rhythm page shows.
#[derive(Clone, Copy, PartialEq, Debug)]
enum TempoSource {
    Played,
    Project,
}

/// A profile's pace (see `stats::pace`), and the minute it was worked out.
type PaceCache = Option<(String, i64, Option<f64>)>;
/// A profile's history, and when it was worked out.
type HistoryCache = Option<(String, Instant, Arc<History>)>;
/// What a loading thread hands over.
type Loaded = (Stats, Arc<History>);

/// How long a cached pace is used before it's worked out again, in minutes.
const PACE_MAX_AGE: i64 = 60;
/// How long a cached history is used.
const HISTORY_MAX_AGE: Duration = Duration::from_secs(120);
/// How long the counter's celebration sparkles.
const CHEER_ANIMATION: Duration = Duration::from_millis(2600);

enum Overlay {
    None,
    About,
    Profiles { scroll: usize },
    NewProfile { text: String, error: Option<String>, audio: bool },
    /// Waiting for a hit; `since` is the monitor's sequence number when Learn was pressed.
    Learn { since: u32 },
    /// Naming `note`. `edited` once the user typed or picked a name.
    NameDrum { note: u8, text: String, edited: bool, error: Option<String> },
}

struct Ui {
    watch: update::Watch,
    /// What the last look at `watch` showed.
    update_shown: update::Shown,
    view: View,
    overlay: Overlay,
    mouse: (f32, f32),
    /// Clickable regions from the last frame, topmost last.
    regions: Vec<(Rect, Action)>,
    /// Tooltip regions from the last frame.
    tips: Vec<(Rect, String)>,
    /// What was under the mouse when the last frame was drawn.
    drawn_hover: (Option<usize>, Option<usize>),
    snapshot: Snapshot,
    seen_hits: u64,
    seen_generation: u64,
    /// Profiles and whether each is an audio profile.
    profiles: Vec<(String, bool)>,
    query: Query,
    stats: Option<Stats>,
    history: Option<Arc<History>>,
    /// The newest load that's done, by its number.
    incoming: Arc<Mutex<Option<(u64, Loaded)>>>,
    /// The number of the last load started; the ones before it aren't wanted any more.
    load: Arc<AtomicU64>,
    loading: bool,
    /// The profile the last load was for, and its settings.
    stats_profile: String,
    stats_kit: Kit,
    /// The profile picked in the stats view, or none to follow the one that's recording.
    viewing: Option<String>,
    pace: Arc<Mutex<PaceCache>>,
    history_cache: Arc<Mutex<HistoryCache>>,
    page: Page,
    tempo_source: TempoSource,
    /// The celebration last shown, and when its sparkle started.
    cheer: Option<Cheer>,
    cheer_started: Option<Instant>,
    /// The mouse cursor last set on the window.
    cursor: MouseCursor,
    kit: Kit,
    kit_scroll: usize,
    seen_recent: u32,
    screenshot_done: bool,
    /// Where the profile picker was drawn, so its list opens under it.
    profile_x: f32,
}

pub struct Editor {
    ctx: WindowContext,
    gl: GlContext,
    canvas: RefCell<Canvas<OpenGl>>,
    font: FontId,
    shared: Arc<Shared>,
    ui: RefCell<Ui>,
    timer: RefCell<Option<TimerHandle>>,
    options: Options,
    /// The layout's size in layout units: at least 800 × 450, and the window's shape.
    dims: Cell<(f32, f32)>,
}

fn handler_error(msg: impl Into<String>) -> HandlerError {
    let msg: String = msg.into();
    HandlerError::from_boxed(msg.into())
}

impl Editor {
    pub fn new(ctx: WindowContext, shared: Arc<Shared>, options: Options) -> Result<Editor, HandlerError> {
        let gl = ctx.gl_context().ok_or_else(|| handler_error("no OpenGL context"))?;
        unsafe { gl.make_current() }.map_err(|e| handler_error(e.to_string()))?;
        let renderer = unsafe { OpenGl::new_from_function_cstr(|s| gl.get_proc_address(s)) }
            .map_err(|e| handler_error(format!("{e:?}")))?;
        let mut canvas = Canvas::new(renderer).map_err(|e| handler_error(format!("{e:?}")))?;
        let font = canvas.add_font_mem(theme::FONT).map_err(|e| handler_error(format!("{e:?}")))?;
        let timer = ctx.create_timer(Duration::from_millis(33)).ok();
        // Give the window its own cursor. Without one, X11 shows the parent's, so the pointer keeps
        // whatever shape it had outside (a resize arrow, say). baseview assumes the arrow is already
        // set and skips setting it again, hence the detour.
        let _ = ctx.set_mouse_cursor(MouseCursor::Text);
        let _ = ctx.set_mouse_cursor(MouseCursor::Default);

        let mut watch = update::Watch::new(
            shared.store().root().join("update.json"),
            "singularity098/modometer",
            "Modometer",
            env!("CARGO_PKG_VERSION"),
        );
        let snapshot = shared.snapshot();
        let cheer = snapshot.cheer.clone();
        let span = options.span.as_deref().and_then(|name| stats::SPANS.into_iter().find(|s| s.label().eq_ignore_ascii_case(name)));
        let page = match options.page.as_deref() {
            Some("rhythm") => Page::Rhythm,
            Some("kit") => Page::Kit,
            _ => Page::History,
        };
        let ui = Ui {
            view: if options.start_in_stats {
                View::Stats
            } else if options.start_in_kit {
                View::Kit
            } else {
                View::Counter
            },
            overlay: if options.start_in_about { Overlay::About } else { Overlay::None },
            mouse: (-1.0, -1.0),
            regions: Vec::new(),
            tips: Vec::new(),
            drawn_hover: (None, None),
            snapshot,
            seen_hits: shared.hits_seen(),
            seen_generation: shared.generation.load(Ordering::Relaxed),
            profiles: list_profiles(&shared),
            query: Query { span: span.unwrap_or(Span::Week), offset: 0 },
            stats: None,
            history: None,
            incoming: Arc::new(Mutex::new(None)),
            load: Arc::new(AtomicU64::new(0)),
            loading: false,
            stats_profile: String::new(),
            stats_kit: shared.kit(),
            viewing: options.stats_of.clone(),
            pace: Arc::new(Mutex::new(None)),
            history_cache: Arc::new(Mutex::new(None)),
            page,
            tempo_source: TempoSource::Played,
            // Already passed when the window opened: no sparkle.
            cheer,
            cheer_started: None,
            kit: shared.kit(),
            cursor: MouseCursor::Default,
            kit_scroll: 0,
            seen_recent: shared.recent_seq(),
            screenshot_done: false,
            profile_x: 16.0,
            update_shown: watch.shown(),
            watch,
        };
        let editor = Editor {
            ctx,
            gl,
            canvas: RefCell::new(canvas),
            font,
            shared,
            ui: RefCell::new(ui),
            timer: RefCell::new(timer),
            options,
            dims: Cell::new((WIDTH as f32, HEIGHT as f32)),
        };
        if editor.ui.borrow().view == View::Stats {
            editor.load_stats(&mut editor.ui.borrow_mut());
        }
        Ok(editor)
    }

    /// How the layout maps onto the window: (scale, layout width, layout height). The layout is
    /// designed at 800 × 450 and scaled so that fits; the other side stretches to the window's shape.
    fn layout(&self) -> (f32, f32, f32) {
        let size = self.ctx.size();
        fit(size.physical.width as f32, size.physical.height as f32)
    }

    /// The layout's width and height (see [`Self::layout`]).
    pub(super) fn w(&self) -> f32 {
        self.dims.get().0
    }

    pub(super) fn h(&self) -> f32 {
        self.dims.get().1
    }

    /// How much wider and taller the layout is than 800 × 450.
    pub(super) fn extra(&self) -> (f32, f32) {
        let (w, h) = self.dims.get();
        ((w - WIDTH as f32).max(0.0), (h - HEIGHT as f32).max(0.0))
    }

    /// Two columns that share the extra width: (left width, right x, right width), from the
    /// 800-wide layout's left width and right x.
    pub(super) fn columns(&self, left_w: f32, right_x: f32) -> (f32, f32, f32) {
        let half = self.extra().0 / 2.0;
        let rx = right_x + half;
        (left_w + half, rx, self.w() - 16.0 - rx)
    }

    /// Hand over things you can click, an I-beam over text fields, the arrow elsewhere.
    fn update_cursor(&self, ui: &mut Ui) {
        let cursor = match ui.regions.iter().rev().find(|(r, _)| r.contains(ui.mouse)).map(|(_, a)| a) {
            Some(Action::Field) => MouseCursor::Text,
            Some(Action::None | Action::CloseOverlay) | None => MouseCursor::Default,
            Some(_) => MouseCursor::Hand,
        };
        if ui.cursor != cursor {
            ui.cursor = cursor;
            let _ = self.ctx.set_mouse_cursor(cursor);
        }
    }

    fn load_stats(&self, ui: &mut Ui) {
        ui.loading = true;
        let recording = self.shared.profile_name();
        let profile = ui.viewing.clone().unwrap_or_else(|| recording.clone());
        ui.stats_kit = if profile == recording {
            self.shared.kit()
        } else {
            Kit::load(&self.shared.store().profile_dir(&profile))
        };
        ui.stats_profile = profile.clone();
        let number = ui.load.fetch_add(1, Ordering::Relaxed) + 1;
        let latest = Arc::clone(&ui.load);
        let shared = Arc::clone(&self.shared);
        let incoming = Arc::clone(&ui.incoming);
        let waker = self.ctx.waker();
        let query = ui.query;
        let pace_cache = Arc::clone(&ui.pace);
        let history_cache = Arc::clone(&ui.history_cache);
        let audio = ui.stats_kit.is_audio();
        update::keep(std::thread::spawn(move || {
            // Clicked on already: only the last one is shown.
            if latest.load(Ordering::Relaxed) != number {
                return;
            }
            let loaded = load(&shared, &profile, query, audio, &pace_cache, &history_cache);
            // Loads can finish out of order.
            let mut incoming = incoming.lock().unwrap();
            if incoming.as_ref().is_none_or(|(other, _)| *other < number) {
                *incoming = Some((number, loaded));
            }
            drop(incoming);
            waker.request_redraw();
        }));
    }

    fn hover_state(ui: &Ui) -> (Option<usize>, Option<usize>) {
        let region = ui.regions.iter().rposition(|(r, _)| r.contains(ui.mouse));
        let tip = ui.tips.iter().rposition(|(r, _)| r.contains(ui.mouse));
        (region, tip)
    }

    fn act(&self, ui: &mut Ui, action: Action) {
        match action {
            Action::OpenProfiles => {
                ui.profiles = list_profiles(&self.shared);
                ui.overlay = Overlay::Profiles { scroll: 0 };
            }
            Action::CloseOverlay => ui.overlay = Overlay::None,
            Action::ShowAbout => ui.overlay = Overlay::About,
            Action::ToggleUpdates => {
                ui.watch.set_enabled(!ui.update_shown.check);
                ui.update_shown = ui.watch.shown();
            }
            Action::UpdateChannel(dev) => {
                ui.watch.set_dev(dev);
                ui.update_shown = ui.watch.shown();
            }
            Action::CheckUpdate => {
                ui.watch.check_now();
                ui.update_shown = ui.watch.shown();
            }
            Action::OpenUpdate => {
                // From a shell that's done at once: no zombie is left in the host, and nothing of ours
                // waits for a browser that stays open.
                let _ = std::process::Command::new("sh")
                    .args(["-c", "xdg-open \"$1\" >/dev/null 2>&1 &", "sh", &ui.watch.page_url()])
                    .status();
            }
            Action::DismissUpdate => {
                ui.watch.dismiss();
                ui.update_shown = ui.watch.shown();
            }
            Action::SelectProfile(name) => {
                self.shared.select_profile(&name);
                ui.kit = self.shared.kit();
                ui.overlay = Overlay::None;
            }
            Action::ViewProfile(name) => {
                ui.viewing = (name != self.shared.profile_name()).then_some(name);
                ui.overlay = Overlay::None;
                self.load_stats(ui);
            }
            Action::NewProfile => {
                ui.overlay = Overlay::NewProfile { text: String::new(), error: None, audio: false };
                let _ = self.ctx.focus();
            }
            Action::CreateProfile => self.create_profile(ui),
            Action::NewProfileAudio(a) => {
                if let Overlay::NewProfile { audio, .. } = &mut ui.overlay {
                    *audio = a;
                }
            }
            Action::Field => {
                let _ = self.ctx.focus();
            }
            Action::ShowStats => {
                ui.view = View::Stats;
                self.load_stats(ui);
            }
            Action::ShowCounter => {
                ui.view = View::Counter;
                // The stats open on the recording profile again.
                ui.viewing = None;
            }
            Action::Span(span) => {
                // Stay where you're looking; a second click goes back to now.
                let today = chrono::Local::now().date_naive();
                let date = if ui.query.span == span { today } else { ui.query.last_day(today) };
                ui.query = Query::containing(span, date, today);
                self.load_stats(ui);
            }
            Action::Prev => {
                ui.query.offset -= 1;
                self.load_stats(ui);
            }
            Action::Next => {
                ui.query.offset = (ui.query.offset + 1).min(0);
                self.load_stats(ui);
            }
            Action::Page(page) => ui.page = page,
            Action::Show(span, date) => {
                ui.query = Query::containing(span, date, chrono::Local::now().date_naive());
                self.load_stats(ui);
            }
            Action::TempoSource(source) => ui.tempo_source = source,
            Action::TogglePedal => {
                let cc = if self.shared.pedal_cc() == 0 { crate::kit::PEDAL_CC } else { 0 };
                self.shared.set_pedal_cc(cc);
                ui.kit = self.shared.kit();
            }
            Action::ShowKit => ui.view = View::Kit,
            Action::Learn => {
                ui.overlay = Overlay::Learn { since: self.shared.recent_seq() };
            }
            Action::PickNote(note) => {
                let text = ui.kit.name(note).unwrap_or("").to_string();
                ui.overlay = Overlay::NameDrum { note, edited: !text.is_empty(), text, error: None };
                let _ = self.ctx.focus();
            }
            Action::Preset(name) => {
                if let Overlay::NameDrum { text, edited, error, .. } = &mut ui.overlay {
                    *text = name.to_string();
                    *edited = true;
                    *error = None;
                }
            }
            Action::SaveDrum => self.save_drum(ui),
            Action::RemoveDrum(note) => {
                let _ = self.shared.set_drum_name(note, None);
                ui.kit = self.shared.kit();
                if matches!(ui.overlay, Overlay::NameDrum { .. }) {
                    ui.overlay = Overlay::None;
                }
            }
            Action::Retrigger(dir) => {
                let ms = ui.kit.retrigger_ms;
                let i = RETRIGGER_CHOICES.iter().position(|&c| c >= ms).unwrap_or(RETRIGGER_CHOICES.len() - 1);
                // `i` is the first choice >= ms (ms may be an in-between value edited by hand).
                let i = if dir < 0 {
                    i.saturating_sub(1)
                } else if RETRIGGER_CHOICES[i] > ms {
                    i
                } else {
                    (i + 1).min(RETRIGGER_CHOICES.len() - 1)
                };
                self.shared.set_retrigger_ms(RETRIGGER_CHOICES[i]);
                ui.kit = self.shared.kit();
            }
            Action::None => {}
        }
    }

    fn create_profile(&self, ui: &mut Ui) {
        if let Overlay::NewProfile { text, error, audio } = &mut ui.overlay {
            let kind = if *audio { Kind::Audio } else { Kind::Midi };
            match self.shared.create_profile_of(text, kind) {
                Ok(_) => {
                    ui.overlay = Overlay::None;
                    ui.kit = self.shared.kit();
                    ui.profiles = list_profiles(&self.shared);
                }
                Err(e) => *error = Some(e),
            }
        }
    }

    fn save_drum(&self, ui: &mut Ui) {
        if let Overlay::NameDrum { note, text, error, .. } = &mut ui.overlay {
            match self.shared.set_drum_name(*note, Some(text)) {
                Ok(()) => {
                    ui.overlay = Overlay::None;
                    ui.kit = self.shared.kit();
                }
                Err(e) => *error = Some(e),
            }
        }
    }

    /// A note-on arrived while learning or naming: (re)target the dialog at it.
    fn on_recent_hit(&self, ui: &mut Ui) {
        let Some(hit) = self.shared.recent_hits().first().copied() else { return };
        let kit_name = ui.kit.name(hit.note).unwrap_or("").to_string();
        match &mut ui.overlay {
            Overlay::Learn { since } if self.shared.recent_seq() != *since => {
                ui.overlay = Overlay::NameDrum { note: hit.note, edited: !kit_name.is_empty(), text: kit_name, error: None };
                let _ = self.ctx.focus();
            }
            Overlay::NameDrum { note, text, edited, error } if *note != hit.note => {
                *note = hit.note;
                *error = None;
                if !*edited || text.is_empty() {
                    *edited = !kit_name.is_empty();
                    *text = kit_name;
                }
            }
            _ => {}
        }
    }

    // ---- Drawing ----

    fn paint_text(&self, size: f32, weight: f32, color: Color, align: Align) -> Paint {
        Paint::color(color)
            .with_font(&[self.font])
            .with_font_size(size)
            .with_font_weight(weight)
            .with_text_align(align)
            .with_text_baseline(Baseline::Middle)
    }

    #[allow(clippy::too_many_arguments)]
    fn text(&self, c: &mut Canvas<OpenGl>, x: f32, y: f32, s: &str, size: f32, color: Color, align: Align) -> f32 {
        let paint = self.paint_text(size, 300.0, color, align);
        c.fill_text(x, y, s, &paint).map(|m| m.width()).unwrap_or(0.0)
    }

    /// Small letter-spaced capitals, for headings.
    fn label(&self, c: &mut Canvas<OpenGl>, x: f32, y: f32, s: &str, color: Color, align: Align) -> f32 {
        let paint = self.paint_text(10.5, 400.0, color, align).with_letter_spacing(1.6);
        c.fill_text(x, y, s.to_uppercase(), &paint).map(|m| m.width()).unwrap_or(0.0)
    }

    fn measure(&self, c: &Canvas<OpenGl>, s: &str, size: f32, weight: f32) -> f32 {
        let paint = self.paint_text(size, weight, Color::white(), Align::Left);
        c.measure_text(0.0, 0.0, s, &paint).map(|m| m.width()).unwrap_or(0.0)
    }

    fn rounded(c: &mut Canvas<OpenGl>, r: Rect, radius: f32, fill: Option<Color>, stroke: Option<Paint>) {
        let mut path = Path::new();
        path.rounded_rect(r.x, r.y, r.w, r.h, radius);
        if let Some(f) = fill {
            c.fill_path(&path, &Paint::color(f));
        }
        if let Some(s) = stroke {
            c.stroke_path(&path, &s.with_line_width(1.0));
        }
    }

    fn hline(c: &mut Canvas<OpenGl>, x0: f32, x1: f32, y: f32, color: Color) {
        let mut path = Path::new();
        path.move_to(x0, y + 0.5);
        path.line_to(x1, y + 0.5);
        c.stroke_path(&path, &Paint::color(color).with_line_width(1.0));
    }

    fn chevron(c: &mut Canvas<OpenGl>, x: f32, y: f32, size: f32, dir: i32, color: Color) {
        // dir: 0 down, -1 left, 1 right
        let mut path = Path::new();
        match dir {
            0 => {
                path.move_to(x - size, y - size * 0.5);
                path.line_to(x, y + size * 0.5);
                path.line_to(x + size, y - size * 0.5);
            }
            d => {
                let d = d as f32;
                path.move_to(x - size * 0.5 * d, y - size);
                path.line_to(x + size * 0.5 * d, y);
                path.line_to(x - size * 0.5 * d, y + size);
            }
        }
        c.stroke_path(&path, &Paint::color(color).with_line_width(1.2));
    }

    /// A text button; returns its rect. Highlighted when hovered or `selected`.
    fn button(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, r: Rect, s: &str, selected: bool, action: Action) -> Rect {
        let reachable = matches!(ui.overlay, Overlay::None);
        self.button_in(c, ui, r, s, selected, action, reachable)
    }

    /// A text button, on a dialog or (if `reachable`, no dialog is in front of it) under one.
    #[allow(clippy::too_many_arguments)]
    fn button_in(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, r: Rect, s: &str, selected: bool, action: Action, reachable: bool) -> Rect {
        let hovered = reachable && r.contains(ui.mouse);
        if hovered {
            Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
        }
        let color = if selected || hovered { theme::text() } else { theme::dim() };
        self.text(c, r.x + r.w / 2.0, r.y + r.h / 2.0, s, 13.5, color, Align::Center);
        if selected {
            let mut path = Path::new();
            path.rect(r.x + r.w * 0.2, r.y + r.h - 2.0, r.w * 0.6, 1.5);
            c.fill_path(&path, &theme::window_gradient(255));
        }
        ui.regions.push((r, action));
        r
    }

    fn draw_counter(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui) {
        let w = self.w();
        // The logo, top left.
        let logo_w = self.draw_logo(c, 26.0, 38.0, 26.0);
        // A click on it says what this is.
        let r = Rect::new(20.0, 10.0, logo_w + 12.0, 44.0);
        ui.regions.push((r, Action::ShowAbout));

        // Profile picker, right of the logo.
        let x = 26.0 + logo_w + 28.0;
        let name = self.fit(c, &ui.snapshot.profile, 15.0, w - 204.0 - x - 40.0);
        let name_w = self.measure(c, &name, 15.0, 300.0);
        let r = Rect::new(x, 14.0, name_w + 40.0, 32.0);
        ui.profile_x = r.x;
        let hovered = r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None);
        if hovered || matches!(ui.overlay, Overlay::Profiles { .. }) {
            Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
        }
        Self::vline(c, r.x - 12.0, 20.0, 40.0, theme::hairline());
        self.text(c, r.x + 12.0, r.y + r.h / 2.0, &name, 15.0, theme::text(), Align::Left);
        Self::chevron(c, r.x + 12.0 + name_w + 14.0, r.y + r.h / 2.0, 3.5, 0, theme::dim());
        ui.regions.push((r, Action::OpenProfiles));

        // Stats, top right.
        let r = Rect::new(w - 100.0, 14.0, 84.0, 32.0);
        let hovered = r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None);
        if hovered {
            Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
        }
        let color = if hovered { theme::text() } else { theme::dim() };
        let (ix, iy) = (r.x + 16.0, r.y + 22.0);
        for (i, h) in [6.0, 11.0, 8.0].iter().enumerate() {
            let mut p = Path::new();
            p.rect(ix + i as f32 * 4.5, iy - h, 2.0, *h);
            c.fill_path(&p, &Paint::color(color));
        }
        self.text(c, r.x + 34.0, r.y + r.h / 2.0, "Stats", 14.0, color, Align::Left);
        ui.regions.push((r, Action::ShowStats));

        // Drums, left of Stats (MIDI profiles only).
        let audio = ui.snapshot.audio;
        let r = Rect::new(w - 196.0, 14.0, 92.0, 32.0);
        if !audio {
        let hovered = r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None);
        if hovered {
            Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
        }
        let color = if hovered { theme::text() } else { theme::dim() };
        let (ix, iy) = (r.x + 21.0, r.y + r.h / 2.0);
        let mut p = Path::new();
        p.ellipse(ix, iy - 3.0, 6.5, 2.5);
        p.move_to(ix - 6.5, iy - 3.0);
        p.line_to(ix - 6.5, iy + 4.0);
        p.move_to(ix + 6.5, iy - 3.0);
        p.line_to(ix + 6.5, iy + 4.0);
        c.stroke_path(&p, &Paint::color(color).with_line_width(1.1));
        let mut p = Path::new();
        p.move_to(ix - 6.5, iy + 4.0);
        p.quad_to(ix, iy + 8.0, ix + 6.5, iy + 4.0);
        c.stroke_path(&p, &Paint::color(color).with_line_width(1.1));
        self.text(c, r.x + 36.0, r.y + r.h / 2.0, "Drums", 14.0, color, Align::Left);
        ui.regions.push((r, Action::ShowKit));
        }

        // The count, in the middle of the space below the top bar: notes, or time played as a
        // running clock.
        let dy = self.extra().1 / 2.0;
        let s = if audio { clock(ui.snapshot.total) } else { commas(ui.snapshot.total) };
        let mut size = 132.0;
        let tw = self.measure(c, &s, size, 200.0);
        if tw > w - 80.0 {
            size *= (w - 80.0) / tw;
        }
        let tw = self.measure(c, &s, size, 200.0);
        let (cx, cy) = (w / 2.0, 208.0 + dy);
        let paint = theme::gradient(cx - tw / 2.0, cy - size * 0.4, cx + tw / 2.0, cy + size * 0.4, 255)
            .with_font(&[self.font])
            .with_font_size(size)
            .with_font_weight(200.0)
            .with_text_align(Align::Center)
            .with_text_baseline(Baseline::Middle);
        let _ = c.fill_text(cx, cy, &s, &paint);

        if audio {
            // A dot that lights while the signal is coming in.
            let label = if ui.snapshot.playing { "playing" } else { "time played" };
            let lw = self.label(c, cx, 300.0 + dy, label, theme::dim(), Align::Center);
            let mut p = Path::new();
            p.circle(cx - lw / 2.0 - 12.0, 300.0 + dy, 3.0);
            if ui.snapshot.playing {
                c.fill_path(&p, &theme::window_gradient(255));
            } else {
                c.stroke_path(&p, &Paint::color(theme::faint()).with_line_width(1.0));
            }
        } else {
            self.label(c, cx, 300.0 + dy, "notes played", theme::dim(), Align::Center);
        }
        let today_s = if audio { clock(ui.snapshot.today) } else { commas(ui.snapshot.today) };
        let mut today = format!("Today  {today_s}");
        if ui.snapshot.streak >= 2 {
            today.push_str(&format!("   ·   {}-day streak", ui.snapshot.streak));
        }
        self.text(c, cx, 332.0 + dy, &today, 14.0, theme::faint().with_alpha(170), Align::Center);

        if let Some(cheer) = &ui.snapshot.cheer {
            let s = match cheer {
                Cheer::Milestone(m) if audio => format!("{} hours played!", commas(*m / 3600)),
                Cheer::Milestone(m) => format!("{} notes!", commas(*m)),
                Cheer::BestDay => "Your best day yet".to_string(),
                Cheer::BestMinute(n) => format!("Your busiest minute yet: {} notes", commas(*n)),
            };
            let sw = self.measure(c, &s, 16.0, 300.0);
            self.gradient_text(c, cx, 372.0 + dy, &s, 16.0, sw, Align::Center);
        }
        if let Some(t) = ui.cheer_started.filter(|t| t.elapsed() < CHEER_ANIMATION) {
            Self::sparkle(c, cx, cy, t.elapsed().as_secs_f32() / CHEER_ANIMATION.as_secs_f32());
        }
    }

    /// The Modometer logo (as in resources/branding: a dot M, "odometer", and a short lane of hits
    /// under it), drawn with its left edge at `x` and the word's baseline at `baseline`. Returns its width.
    fn draw_logo(&self, c: &mut Canvas<OpenGl>, x: f32, baseline: f32, size: f32) -> f32 {
        // The M: a 5 x 5 grid of dots on a 14-unit pitch, lower dots a little smaller, like
        // softer hits. It stands 1.45 x Jost's cap height (0.7 em) and sits on the baseline.
        const LIT: [(u8, u8); 13] =
            [(0, 0), (0, 1), (0, 2), (0, 3), (0, 4), (4, 0), (4, 1), (4, 2), (4, 3), (4, 4), (1, 1), (2, 2), (3, 1)];
        let k = size * 0.7 * 1.45 / 67.4;
        let top = baseline - 67.4 * k;
        let m_w = 67.2 * k;
        let paint = theme::gradient(x, top, x + m_w, baseline, 255);
        let mut p = Path::new();
        for (col, row) in LIT {
            let r = (5.6 - row as f32 * 0.45) * k;
            p.circle(x + (5.6 + col as f32 * 14.0) * k, top + (5.6 + row as f32 * 14.0) * k, r);
        }
        c.fill_path(&p, &paint);

        let tx = x + m_w + size * 0.06;
        let paint = Paint::color(theme::text())
            .with_font(&[self.font])
            .with_font_size(size)
            .with_font_weight(300.0)
            .with_text_align(Align::Left)
            .with_text_baseline(Baseline::Alphabetic);
        let word_w = c.fill_text(tx, baseline, "odometer", &paint).map(|m| m.width()).unwrap_or(0.0);
        let logo_w = tx + word_w - x;

        // The hit lane: shorter than the logo and centred under it.
        const VEL: [f32; 12] = [1.0, 0.3, 0.55, 0.3, 0.85, 0.3, 0.55, 0.65, 1.0, 0.4, 0.9, 0.6];
        let lane_w = logo_w * 0.6;
        let (lx, ly) = (x + (logo_w - lane_w) / 2.0, baseline + size * 0.5);
        Self::hline(c, lx - 2.0, lx + lane_w + 2.0, ly, theme::hairline());
        let mut p = Path::new();
        let step = lane_w / (VEL.len() - 1) as f32;
        for (i, v) in VEL.iter().enumerate() {
            p.circle(lx + i as f32 * step, ly, size * (0.03 + v * 0.07));
        }
        c.fill_path(&p, &theme::gradient(lx, ly, lx + lane_w, ly, 255));
        logo_w
    }

    fn vline(c: &mut Canvas<OpenGl>, x: f32, y0: f32, y1: f32, color: Color) {
        let mut p = Path::new();
        p.rect(x, y0, 1.0, y1 - y0);
        c.fill_path(&p, &Paint::color(color));
    }

    /// A burst of sparks from (x, y), `k` from 0 (start) to 1 (gone).
    fn sparkle(c: &mut Canvas<OpenGl>, x: f32, y: f32, k: f32) {
        let ease = 1.0 - (1.0 - k).powi(3);
        let alpha = ((1.0 - k) * 255.0) as u8;
        for i in 0..28 {
            let a = i as f32 / 28.0 * std::f32::consts::TAU + (i % 3) as f32 * 0.21;
            let reach = 150.0 + (i % 5) as f32 * 34.0;
            let (dx, dy) = (a.cos() * reach * ease * 1.6, a.sin() * reach * ease * 0.7);
            let mut p = Path::new();
            p.circle(x + dx, y + dy, 1.2 + (i % 4) as f32 * 0.6 * (1.0 - k));
            let col = [theme::PINK, theme::VIOLET, theme::INDIGO][i % 3];
            c.fill_path(&p, &Paint::color(Color::rgba(col.0, col.1, col.2, alpha)));
        }
    }

    /// The profile list: on the stats view it picks whose stats to show, elsewhere the profile
    /// that's recording.
    fn draw_profiles(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, scroll: &mut usize) {
        let stats = ui.view == View::Stats;
        // Click outside closes.
        ui.regions.push((Rect::new(0.0, 0.0, self.w(), self.h()), Action::CloseOverlay));
        let recording = ui.snapshot.profile.clone();
        let current = if stats { ui.stats_profile.clone() } else { recording.clone() };
        let item_h = 32.0;
        let max_items = 10usize;
        let n = ui.profiles.len();
        *scroll = (*scroll).min(n.saturating_sub(max_items));
        let shown = n.min(max_items);
        let panel = Rect::new(ui.profile_x, 50.0, 280.0, shown as f32 * item_h + item_h + 13.0);
        Self::rounded(c, panel, 6.0, Some(theme::popup_fill()), Some(Paint::color(theme::hairline())));
        ui.regions.push((panel, Action::None));
        let mut y = panel.y + 4.0;
        for (name, audio) in ui.profiles.iter().skip(*scroll).take(shown).cloned().collect::<Vec<_>>() {
            let r = Rect::new(panel.x + 4.0, y, panel.w - 8.0, item_h);
            if r.contains(ui.mouse) {
                Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
            }
            let selected = name == current;
            if selected {
                let mut p = Path::new();
                p.circle(r.x + 14.0, r.y + r.h / 2.0, 2.5);
                c.fill_path(&p, &theme::window_gradient(255));
            }
            let color = if selected { theme::text() } else { theme::text().with_alpha(170) };
            let tag = match (audio, stats && name == recording) {
                (true, true) => "audio · recording",
                (true, false) => "audio",
                (false, true) => "recording",
                (false, false) => "",
            };
            let tag_w = if tag.is_empty() { 0.0 } else { self.measure(c, tag, 11.5, 300.0) + 12.0 };
            let fitted = self.fit(c, &name, 14.0, r.w - 40.0 - tag_w);
            self.text(c, r.x + 28.0, r.y + r.h / 2.0, &fitted, 14.0, color, Align::Left);
            if !tag.is_empty() {
                self.text(c, r.x + r.w - 12.0, r.y + r.h / 2.0, tag, 11.5, theme::faint(), Align::Right);
            }
            ui.regions.push((r, if stats { Action::ViewProfile(name) } else { Action::SelectProfile(name) }));
            y += item_h;
        }
        Self::hline(c, panel.x + 10.0, panel.x + panel.w - 10.0, y + 2.0, theme::hairline());
        let r = Rect::new(panel.x + 4.0, y + 5.0, panel.w - 8.0, item_h);
        if stats {
            self.text(c, r.x + 14.0, r.y + r.h / 2.0, "Only changes whose stats you see", 12.0, theme::faint(), Align::Left);
            return;
        }
        let hovered = r.contains(ui.mouse);
        if hovered {
            Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
        }
        self.text(c, r.x + 28.0, r.y + r.h / 2.0, "New profile…", 14.0, if hovered { theme::text() } else { theme::dim() }, Align::Left);
        let mut p = Path::new();
        p.move_to(r.x + 10.0, r.y + r.h / 2.0);
        p.line_to(r.x + 18.0, r.y + r.h / 2.0);
        p.move_to(r.x + 14.0, r.y + r.h / 2.0 - 4.0);
        p.line_to(r.x + 14.0, r.y + r.h / 2.0 + 4.0);
        c.stroke_path(&p, &Paint::color(theme::dim()).with_line_width(1.2));
        ui.regions.push((r, Action::NewProfile));
    }

    /// A text field with a caret after its text, or a hint while it's empty. Of a text too long for
    /// it, the end shows.
    fn text_field(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, r: Rect, text: &str, hint: &str) {
        Self::rounded(c, r, 4.0, Some(Color::rgba(0, 0, 0, 120)), Some(Paint::color(theme::hairline())));
        ui.regions.push((r, Action::Field));
        let y = r.y + r.h / 2.0;
        let tw = if text.is_empty() { 0.0 } else { self.measure(c, text, 15.0, 300.0) };
        let x = r.x + 12.0 - (tw - (r.w - 26.0)).max(0.0);
        c.save();
        c.scissor(r.x + 8.0, r.y, r.w - 16.0, r.h);
        if text.is_empty() {
            self.text(c, x, y, hint, 15.0, theme::faint(), Align::Left);
        } else {
            self.text(c, x, y, text, 15.0, theme::text(), Align::Left);
        }
        let mut caret = Path::new();
        caret.rect(x + tw + 1.0, r.y + 10.0, 1.0, r.h - 20.0);
        c.fill_path(&caret, &theme::window_gradient(255));
        c.restore();
    }

    fn draw_new_profile(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, text: &str, error: Option<&str>, audio: bool) {
        let (w, h) = (self.w(), self.h());
        let mut p = Path::new();
        p.rect(0.0, 0.0, w, h);
        c.fill_path(&p, &Paint::color(Color::rgba(0, 0, 0, 150)));
        ui.regions.push((Rect::new(0.0, 0.0, w, h), Action::None));
        let panel = Rect::new(w / 2.0 - 190.0, h / 2.0 - 120.0, 380.0, 240.0);
        Self::rounded(c, panel, 8.0, Some(theme::popup_fill()), Some(theme::window_gradient(140)));
        self.label(c, panel.x + 24.0, panel.y + 30.0, "New profile", theme::dim(), Align::Left);

        let field = Rect::new(panel.x + 24.0, panel.y + 52.0, panel.w - 48.0, 38.0);
        self.text_field(c, ui, field, text, if audio { "Bass, Vocals, …" } else { "Drums, Keys, …" });

        // What it counts: MIDI notes, or time with an audio signal.
        let half = (field.w - 4.0) / 2.0;
        for (i, (label, a)) in [("MIDI · notes", false), ("Audio · time", true)].into_iter().enumerate() {
            let r = Rect::new(field.x + i as f32 * (half + 4.0), panel.y + 100.0, half, 30.0);
            let selected = audio == a;
            let hovered = r.contains(ui.mouse);
            let stroke = if selected { theme::window_gradient(200) } else { Paint::color(theme::hairline()) };
            Self::rounded(c, r, 4.0, hovered.then(theme::hover_fill), Some(stroke));
            let color = if selected || hovered { theme::text() } else { theme::dim() };
            self.text(c, r.x + r.w / 2.0, r.y + r.h / 2.0, label, 13.5, color, Align::Center);
            ui.regions.push((r, Action::NewProfileAudio(a)));
        }
        let about = if audio { "Counts the time a signal comes in, by the second" } else { "Counts every note played" };
        self.text(c, field.x, panel.y + 146.0, about, 12.0, theme::faint(), Align::Left);
        if let Some(e) = error {
            self.text(c, panel.x + 24.0, panel.y + 166.0, e, 12.5, Color::rgba(240, 150, 170, 220), Align::Left);
        }
        let cancel = Rect::new(panel.x + panel.w - 210.0, panel.y + panel.h - 54.0, 88.0, 32.0);
        let create = Rect::new(panel.x + panel.w - 112.0, panel.y + panel.h - 54.0, 88.0, 32.0);
        for (r, s, a) in [(cancel, "Cancel", Action::CloseOverlay), (create, "Create", Action::CreateProfile)] {
            let hovered = r.contains(ui.mouse);
            let stroke = if a == Action::CreateProfile { theme::window_gradient(200) } else { Paint::color(theme::hairline()) };
            Self::rounded(c, r, 4.0, hovered.then(theme::hover_fill), Some(stroke));
            self.text(c, r.x + r.w / 2.0, r.y + r.h / 2.0, s, 13.5, if hovered { theme::text() } else { theme::dim() }, Align::Center);
            ui.regions.push((r, a));
        }
    }

    /// A newer build is out: along the bottom of the counter, with a way to close it.
    fn draw_update_notice(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui) {
        if ui.update_shown.notice.is_empty() {
            return;
        }
        let notice = ui.update_shown.notice.clone();
        let text_w = self.measure(c, &notice, 13.5, 400.0);
        let r = Rect::new((self.w() - text_w - 130.0) / 2.0, self.h() - 40.0, text_w + 130.0, 30.0);
        Self::rounded(c, r, 4.0, Some(theme::popup_fill()), Some(theme::window_gradient(140)));
        ui.regions.push((r, Action::None));
        self.text(c, r.x + 12.0, r.y + r.h / 2.0, &notice, 13.5, theme::text(), Align::Left);
        let open = Rect::new(r.x + text_w + 20.0, r.y, 56.0, r.h);
        self.button(c, ui, open, "Open", false, Action::OpenUpdate);
        let close = Rect::new(open.x + open.w, r.y, 48.0, r.h);
        self.button(c, ui, close, "Close", false, Action::DismissUpdate);
    }

    fn draw_about(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui) {
        let (w, h) = (self.w(), self.h());
        let mut p = Path::new();
        p.rect(0.0, 0.0, w, h);
        c.fill_path(&p, &Paint::color(Color::rgba(0, 0, 0, 150)));
        ui.regions.push((Rect::new(0.0, 0.0, w, h), Action::CloseOverlay));
        let panel = Rect::new(w / 2.0 - 190.0, h / 2.0 - 220.0, 380.0, 440.0);
        Self::rounded(c, panel, 8.0, Some(theme::popup_fill()), Some(theme::window_gradient(140)));
        ui.regions.push((panel, Action::None));
        let cx = w / 2.0;
        // Drawn out of sight first: the logo's width is only known once it's drawn.
        let logo_w = self.draw_logo(c, -1000.0, -1000.0, 32.0);
        self.draw_logo(c, cx - logo_w / 2.0, panel.y + 54.0, 32.0);
        let version = update::version_line(env!("CARGO_PKG_VERSION"), update::build(), update::channel());
        self.text(c, cx, panel.y + 94.0, &version, 13.0, theme::dim(), Align::Center);
        self.text(c, cx, panel.y + 116.0, "Counts every note you play, forever", 13.0, theme::dim(), Align::Center);
        Self::hline(c, panel.x + 24.0, panel.x + panel.w - 24.0, panel.y + 140.0, theme::hairline());
        self.label(c, cx, panel.y + 164.0, "Free software by", theme::dim(), Align::Center);
        let logo_w = 190.0;
        lunar_magma::draw(c, cx - logo_w / 2.0, panel.y + 180.0, logo_w, theme::text());
        let y = panel.y + 180.0 + lunar_magma::height(logo_w);
        self.text(c, cx, y + 24.0, "MIT license  ·  github.com/singularity098/Modometer", 12.0, theme::dim(), Align::Center);
        // The update check: on or off, and which builds.
        let (check, dev) = (ui.update_shown.check, ui.update_shown.dev);
        let top = panel.y + panel.h - 128.0;
        let mut x = cx - 172.0;
        for (label, width, selected, action) in [
            (if check { "Update check: on" } else { "Update check: off" }, 150.0, false, Action::ToggleUpdates),
            ("Releases", 84.0, !dev, Action::UpdateChannel(false)),
            ("Dev builds", 98.0, dev, Action::UpdateChannel(true)),
        ] {
            let r = Rect::new(x, top, width, 28.0);
            let hovered = r.contains(ui.mouse);
            Self::rounded(c, r, 4.0, (hovered || selected).then(theme::hover_fill), Some(Paint::color(theme::hairline())));
            let color = if hovered || selected { theme::text() } else { theme::dim() };
            self.text(c, r.x + r.w / 2.0, r.y + r.h / 2.0, label, 13.0, color, Align::Center);
            ui.regions.push((r, action));
            x += width + 6.0;
        }
        // Check Now, with what it answered beside it and a way to a later build.
        let status = ui.update_shown.status.clone();
        let newer = ui.update_shown.newer;
        let status_w = self.measure(c, &status, 12.0, 400.0);
        let buttons_w = 96.0 + if newer { 6.0 + 64.0 } else { 0.0 };
        let y = panel.y + panel.h - 88.0;
        let x = cx - (status_w + 12.0 + buttons_w) / 2.0;
        self.text(c, x, y + 14.0, &status, 12.0, theme::dim(), Align::Left);
        let check = Rect::new(x + status_w + 12.0, y, 96.0, 28.0);
        self.button_in(c, ui, check, "Check Now", false, Action::CheckUpdate, true);
        if newer {
            let get = Rect::new(check.x + check.w + 6.0, y, 64.0, 28.0);
            self.button_in(c, ui, get, "Get it", false, Action::OpenUpdate, true);
        }
        let r = Rect::new(cx - 44.0, panel.y + panel.h - 46.0, 88.0, 30.0);
        let hovered = r.contains(ui.mouse);
        Self::rounded(c, r, 4.0, hovered.then(theme::hover_fill), Some(Paint::color(theme::hairline())));
        self.text(c, cx, r.y + r.h / 2.0, "Close", 13.5, if hovered { theme::text() } else { theme::dim() }, Align::Center);
        ui.regions.push((r, Action::CloseOverlay));
    }

    /// A heatmap: rows of cells (the top row first), brighter for more. `tip` gives a cell's tooltip
    /// title and value, from its row and column.
    fn heat(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, area: Rect, rows: &[&[u64]], tip: &dyn Fn(usize, usize) -> (String, String)) {
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0).max(1);
        let max = rows.iter().flat_map(|r| r.iter()).copied().max().unwrap_or(0).max(1) as f32;
        let (sw, sh) = (area.w / cols as f32, area.h / rows.len().max(1) as f32);
        let gap = |slot: f32| if slot >= 6.0 { 2.0 } else if slot >= 3.0 { 1.0 } else { 0.0 };
        let (cw, ch) = (sw - gap(sw), sh - gap(sh));
        let radius = (cw.min(ch) / 4.0).min(2.0);
        let mut empty = Path::new();
        for (row, cells) in rows.iter().enumerate() {
            for (col, &n) in cells.iter().enumerate() {
                let slot = Rect::new(area.x + col as f32 * sw, area.y + row as f32 * sh, sw, sh);
                if n == 0 {
                    empty.rounded_rect(slot.x, slot.y, cw, ch, radius);
                } else {
                    let mut p = Path::new();
                    p.rounded_rect(slot.x, slot.y, cw, ch, radius);
                    let alpha = 50.0 + 205.0 * (n as f32 / max).sqrt();
                    c.fill_path(&p, &theme::gradient(area.x, area.y, area.x + area.w, area.y + area.h, alpha as u8));
                }
                if slot.contains(ui.mouse) && matches!(ui.overlay, Overlay::None) {
                    let mut p = Path::new();
                    p.rounded_rect(slot.x, slot.y, cw, ch, radius);
                    c.stroke_path(&p, &Paint::color(Color::rgba(255, 255, 255, 160)).with_line_width(1.0));
                }
                let (title, value) = tip(row, col);
                ui.tips.push((slot, format!("{title}\n{value}")));
            }
        }
        c.fill_path(&empty, &Paint::color(theme::hairline().with_alpha(14)));
    }

    /// When a trend's buckets were, under it: about six labels, evenly spread.
    fn trend_axis(&self, c: &mut Canvas<OpenGl>, area: Rect, stats: &Stats) {
        let n = stats.counts.len();
        let slot = area.w / n.max(1) as f32;
        for i in (0..n).step_by(n.div_ceil(6).max(1)) {
            self.text(c, area.x + (i as f32 + 0.5) * slot, area.y + area.h + 11.0, &stats.axis_label(i), 10.0, theme::faint(), Align::Center);
        }
    }

    fn draw_tooltip(&self, c: &mut Canvas<OpenGl>, ui: &Ui) {
        if !matches!(ui.overlay, Overlay::None) {
            return;
        }
        let Some(i) = ui.tips.iter().rposition(|(r, _)| r.contains(ui.mouse)) else { return };
        let text = &ui.tips[i].1;
        let (title, value) = text.split_once('\n').unwrap_or((text, ""));
        let w = self.measure(c, title, 12.5, 300.0).max(self.measure(c, value, 15.0, 300.0)) + 24.0;
        let h = 46.0;
        let mut x = ui.mouse.0 + 14.0;
        if x + w > self.w() - 8.0 {
            x = ui.mouse.0 - 14.0 - w;
        }
        let y = (ui.mouse.1 - h - 10.0).max(8.0);
        let r = Rect::new(x, y, w, h);
        Self::rounded(c, r, 5.0, Some(theme::popup_fill()), Some(Paint::color(theme::hairline())));
        self.text(c, x + 12.0, y + 15.0, title, 12.5, theme::dim(), Align::Left);
        let paint = theme::gradient(x, y, x + w, y + h, 255)
            .with_font(&[self.font])
            .with_font_size(15.0)
            .with_font_weight(300.0)
            .with_text_baseline(Baseline::Middle);
        let _ = c.fill_text(x + 12.0, y + 32.0, value, &paint);
    }

    fn draw_stats(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui) {
        let w = self.w();
        // Top bar: back, profile, pages.
        self.top_bar(c, ui);
        let kit_page = if ui.stats_kit.is_drums() { "Kit" } else { "Keys" };
        let audio = ui.stats_kit.is_audio();
        // An audio profile only has the history page, so it needs no tabs.
        let page_shown = if audio { Page::History } else { ui.page };
        let mut x = w - 16.0;
        for (page, name) in [(Page::Kit, kit_page), (Page::Rhythm, "Rhythm"), (Page::History, "History")].into_iter().filter(|_| !audio) {
            x -= 68.0;
            self.button(c, ui, Rect::new(x, 12.0, 68.0, 32.0), name, ui.page == page, Action::Page(page));
        }
        Self::hline(c, 16.0, w - 16.0, 52.0, theme::hairline());

        // Range row: ‹ title › and notes on the left, the span on the right.
        let q = ui.query;
        let (title, total) = match &ui.stats {
            Some(s) => (s.title.clone(), s.total),
            None => (String::new(), 0),
        };
        let mut x = 16.0;
        if q.span != Span::All {
            let r = Rect::new(x, 60.0, 28.0, 30.0);
            let hovered = r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None);
            if hovered {
                Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
            }
            Self::chevron(c, r.x + 14.0, r.y + 15.0, 5.0, -1, if hovered { theme::text() } else { theme::dim() });
            ui.regions.push((r, Action::Prev));
            x += 32.0;
        }
        let tw = self.text(c, x + 4.0, 75.0, &title, 15.0, theme::text(), Align::Left);
        x += tw + 12.0;
        if q.span != Span::All {
            let enabled = q.offset < 0;
            let r = Rect::new(x, 60.0, 28.0, 30.0);
            let hovered = enabled && r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None);
            if hovered {
                Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
            }
            let col = if !enabled { theme::faint().with_alpha(40) } else if hovered { theme::text() } else { theme::dim() };
            Self::chevron(c, r.x + 14.0, r.y + 15.0, 5.0, 1, col);
            if enabled {
                ui.regions.push((r, Action::Next));
            }
        }
        let mut sx = w - 16.0;
        for span in stats::SPANS.iter().rev() {
            let bw = 52.0;
            sx -= bw;
            self.button(c, ui, Rect::new(sx, 60.0, bw, 30.0), span.label(), q.span == *span, Action::Span(*span));
        }
        if ui.stats.is_some() {
            let total_s = if audio { format!("{} played", seconds_text(total)) } else { format!("{} notes", commas(total)) };
            let tx = x + if q.span != Span::All { 44.0 } else { 8.0 };
            if tx + self.measure(c, &total_s, 15.0, 300.0) < sx - 8.0 {
                self.gradient_text(c, tx, 75.0, &total_s, 15.0, 160.0, Align::Left);
            }
        }

        let loading_alpha = if ui.loading { 0.5 } else { 1.0 };
        c.save();
        c.set_global_alpha(loading_alpha);
        if let Some(stats) = ui.stats.take() {
            match page_shown {
                Page::History => self.draw_history(c, ui, &stats),
                Page::Rhythm => self.draw_rhythm(c, ui, &stats),
                Page::Kit if ui.stats_kit.is_drums() => self.draw_kit_stats(c, ui, &stats),
                Page::Kit => self.draw_keys_stats(c, ui, &stats),
            }
            ui.stats = Some(stats);
        }
        c.restore();
    }

    /// A line of parts separated by dots, each with an optional tooltip; parts that don't fit
    /// before `limit` are dropped.
    fn parts_line(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, x: f32, y: f32, limit: f32, parts: Vec<(String, Option<(String, String)>)>) {
        let mut x = x;
        for (i, (text, tip)) in parts.into_iter().enumerate() {
            let sep = if i > 0 { "  ·  " } else { "" };
            let sep_w = self.measure(c, sep, 12.5, 300.0);
            let tw = self.measure(c, &text, 12.5, 300.0);
            if x + sep_w + tw > limit {
                break;
            }
            self.text(c, x, y, sep, 12.5, theme::faint(), Align::Left);
            x += sep_w;
            self.text(c, x, y, &text, 12.5, theme::dim(), Align::Left);
            if let Some((title, value)) = tip {
                ui.tips.push((Rect::new(x, y - 10.0, tw, 20.0), format!("{title}\n{value}")));
            }
            x += tw;
        }
    }

    /// Values per bucket as dots joined by a line (gaps where there's no value), on a scale fitted
    /// to them. `tip` gives each bucket's tooltip title and value.
    #[allow(clippy::too_many_arguments)]
    fn series(
        &self,
        c: &mut Canvas<OpenGl>,
        ui: &mut Ui,
        area: Rect,
        values: &[Option<f64>],
        axis: &dyn Fn(f64) -> String,
        tip: &dyn Fn(usize) -> (String, String),
    ) {
        let n = values.len().max(1);
        let present: Vec<f64> = values.iter().flatten().copied().collect();
        let slot = area.w / n as f32;
        let hovered = if area.contains(ui.mouse) && matches!(ui.overlay, Overlay::None) {
            Some((((ui.mouse.0 - area.x) / slot) as usize).min(n - 1))
        } else {
            None
        };
        if let Some(i) = hovered {
            let mut col = Path::new();
            col.rect(area.x + i as f32 * slot, area.y, slot.max(1.0), area.h);
            c.fill_path(&col, &Paint::color(theme::hover_fill()));
        }
        for i in 0..n.min(values.len()) {
            let (title, value) = tip(i);
            ui.tips.push((Rect::new(area.x + i as f32 * slot, area.y, slot, area.h), format!("{title}\n{value}")));
        }
        if present.is_empty() {
            return;
        }
        let lo = present.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = present.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let pad = ((hi - lo) * 0.15).max(hi.abs() * 0.05).max(1.0);
        let (lo, hi) = ((lo - pad).max(0.0), hi + pad);
        let y_of = |v: f64| area.y + area.h - ((v - lo) / (hi - lo).max(1e-9)) as f32 * area.h;
        self.text(c, area.x - 8.0, area.y, &axis(hi), 11.0, theme::faint(), Align::Right);
        self.text(c, area.x - 8.0, area.y + area.h / 2.0, &axis((lo + hi) / 2.0), 11.0, theme::faint(), Align::Right);
        self.text(c, area.x - 8.0, area.y + area.h, &axis(lo), 11.0, theme::faint(), Align::Right);
        let mut line = Path::new();
        let mut dots = Path::new();
        let mut prev = false;
        let r = (slot * 0.3).clamp(1.2, 3.0);
        for (i, v) in values.iter().enumerate() {
            match v {
                Some(v) => {
                    let (x, y) = (area.x + i as f32 * slot + slot / 2.0, y_of(*v));
                    if prev {
                        line.line_to(x, y);
                    } else {
                        line.move_to(x, y);
                    }
                    dots.circle(x, y, r);
                    prev = true;
                }
                None => prev = false,
            }
        }
        let paint = theme::gradient(area.x, area.y, area.x + area.w, area.y + area.h, 200);
        c.stroke_path(&line, &paint.clone().with_line_width(1.2));
        c.fill_path(&dots, &paint);
        if let Some(Some(v)) = hovered.map(|i| values[i]) {
            let i = hovered.unwrap_or(0);
            let mut p = Path::new();
            p.circle(area.x + i as f32 * slot + slot / 2.0, y_of(v), r + 1.5);
            c.fill_path(&p, &Paint::color(Color::rgba(255, 255, 255, 200)));
        }
    }

    fn small_toggle(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, r: Rect, s: &str, selected: bool, action: Action) {
        let hovered = r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None);
        if hovered {
            Self::rounded(c, r, 4.0, Some(theme::hover_fill()), None);
        }
        let color = if selected { theme::text() } else if hovered { theme::text().with_alpha(170) } else { theme::faint() };
        self.text(c, r.x + r.w / 2.0, r.y + r.h / 2.0, s, 12.0, color, Align::Center);
        if selected {
            let mut p = Path::new();
            p.rect(r.x + r.w * 0.25, r.y + r.h - 2.0, r.w * 0.5, 1.0);
            c.fill_path(&p, &theme::window_gradient(255));
        }
        ui.regions.push((r, action));
    }

    fn render(&self) -> Result<(), HandlerError> {
        unsafe { self.gl.make_current() }.map_err(|e| handler_error(e.to_string()))?;
        let size = self.ctx.size();
        let (pw, ph) = (size.physical.width, size.physical.height);
        let (scale, lw, lh) = self.layout();
        self.dims.set((lw, lh));
        let mut canvas = self.canvas.borrow_mut();
        let c = &mut *canvas;
        c.set_size(pw, ph, 1.0);
        c.clear_rect(0, 0, pw, ph, theme::background());
        c.reset_transform();
        c.scale(scale, scale);

        let mut ui = self.ui.borrow_mut();
        let ui = &mut *ui;
        let incoming = ui.incoming.lock().unwrap().take();
        if let Some((_, (s, h))) = incoming.filter(|(number, _)| *number == ui.load.load(Ordering::Relaxed)) {
            ui.stats = Some(s);
            ui.history = Some(h);
            ui.loading = false;
        }
        ui.snapshot = self.shared.snapshot();
        ui.kit = self.shared.kit();
        // An audio profile has no drums view.
        if ui.kit.is_audio() && ui.view == View::Kit {
            ui.view = View::Counter;
        }
        // The host can switch profiles too (it restored an earlier state, say).
        if ui.view == View::Stats && ui.stats_profile != *ui.viewing.as_ref().unwrap_or(&ui.snapshot.profile) {
            self.load_stats(ui);
        }
        // The recording profile's settings can change while its stats show.
        if ui.stats_profile == ui.snapshot.profile {
            ui.stats_kit = ui.kit.clone();
        }
        // A new celebration sparkles (a busier minute than the last busiest doesn't again).
        let kind = |c: &Option<Cheer>| match c {
            Some(Cheer::Milestone(m)) => Some((0, *m)),
            Some(Cheer::BestDay) => Some((1, 0)),
            Some(Cheer::BestMinute(_)) => Some((2, 0)),
            None => None,
        };
        if kind(&ui.snapshot.cheer) != kind(&ui.cheer) {
            if ui.snapshot.cheer.is_some() {
                ui.cheer_started = Some(Instant::now());
            }
            ui.cheer = ui.snapshot.cheer.clone();
        }
        ui.regions.clear();
        ui.tips.clear();
        match ui.view {
            View::Counter => {
                self.draw_counter(c, ui);
                self.draw_update_notice(c, ui);
            }
            View::Stats => self.draw_stats(c, ui),
            View::Kit => self.draw_kit(c, ui),
        }
        let mut overlay = std::mem::replace(&mut ui.overlay, Overlay::None);
        // Draw overlays with the hover state they'd have (overlay set back first).
        match &mut overlay {
            Overlay::None => self.draw_tooltip(c, ui),
            Overlay::About => {
                ui.overlay = Overlay::About;
                self.draw_about(c, ui);
            }
            Overlay::Profiles { scroll } => {
                let mut s = *scroll;
                ui.overlay = Overlay::Profiles { scroll: s };
                self.draw_profiles(c, ui, &mut s);
                *scroll = s;
            }
            Overlay::NewProfile { text, error, audio } => {
                ui.overlay = Overlay::NewProfile { text: String::new(), error: None, audio: *audio };
                self.draw_new_profile(c, ui, text, error.as_deref(), *audio);
            }
            Overlay::Learn { .. } => {
                ui.overlay = Overlay::Learn { since: 0 };
                self.draw_learn(c, ui);
            }
            Overlay::NameDrum { note, text, error, .. } => {
                ui.overlay = Overlay::Learn { since: 0 };
                self.draw_name_drum(c, ui, *note, text, error.as_deref());
            }
        }
        ui.overlay = overlay;
        ui.drawn_hover = Self::hover_state(ui);
        self.update_cursor(ui);
        c.flush();
        drop(canvas);

        if let (Some(path), false) = (&self.options.screenshot, ui.screenshot_done) {
            let ready = ui.view != View::Stats || (ui.stats.is_some() && !ui.loading);
            if ready {
                ui.screenshot_done = true;
                self.save_screenshot(path);
            }
        }
        self.gl.swap_buffers().map_err(|e| handler_error(e.to_string()))?;
        Ok(())
    }

    fn save_screenshot(&self, path: &std::path::Path) {
        let Ok(img) = self.canvas.borrow_mut().screenshot() else { return };
        let (w, h) = (img.width() as u32, img.height() as u32);
        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
        for px in img.pixels() {
            bytes.extend_from_slice(&[px.r, px.g, px.b, px.a]);
        }
        write_png(path, w, h, &bytes);
        eprintln!("screenshot saved to {}", path.display());
        std::process::exit(0);
    }

    fn on_key(&self, ui: &mut Ui, ev: &keyboard_types::KeyboardEvent) -> bool {
        if ev.state != KeyState::Down {
            return matches!(ui.overlay, Overlay::NewProfile { .. } | Overlay::NameDrum { .. });
        }
        match &mut ui.overlay {
            Overlay::NewProfile { text, error, .. } => {
                match &ev.key {
                    Key::Named(NamedKey::Enter) => {
                        self.create_profile(ui);
                        return true;
                    }
                    Key::Named(NamedKey::Escape) => ui.overlay = Overlay::None,
                    Key::Named(NamedKey::Backspace) => {
                        text.pop();
                        *error = None;
                    }
                    Key::Character(s) if !ev.modifiers.ctrl() && !ev.modifiers.meta() => {
                        if text.chars().count() < crate::store::MAX_PROFILE_NAME {
                            text.extend(s.chars().filter(|c| !c.is_control()));
                        }
                        *error = None;
                    }
                    _ => {}
                }
                true
            }
            Overlay::NameDrum { text, edited, error, .. } => {
                match &ev.key {
                    Key::Named(NamedKey::Enter) => {
                        self.save_drum(ui);
                        return true;
                    }
                    Key::Named(NamedKey::Escape) => ui.overlay = Overlay::None,
                    Key::Named(NamedKey::Backspace) => {
                        text.pop();
                        *edited = true;
                        *error = None;
                    }
                    Key::Character(s) if !ev.modifiers.ctrl() && !ev.modifiers.meta() => {
                        if text.chars().count() < crate::kit::MAX_DRUM_NAME {
                            text.extend(s.chars().filter(|c| !c.is_control()));
                        }
                        *edited = true;
                        *error = None;
                    }
                    _ => {}
                }
                true
            }
            Overlay::About | Overlay::Profiles { .. } | Overlay::Learn { .. } => {
                if ev.key == Key::Named(NamedKey::Escape) {
                    ui.overlay = Overlay::None;
                    return true;
                }
                false
            }
            Overlay::None => false,
        }
    }
}

impl WindowHandler for Editor {
    fn draw(&self) -> Result<(), HandlerError> {
        self.render()
    }

    fn resized(&self, new_size: WindowSize) -> Result<(), HandlerError> {
        if let Some(scale) = self.options.remember_size {
            let (w, h) = (new_size.physical.width as f32 / scale, new_size.physical.height as f32 / scale);
            // Not a size that's only passing (some hosts start from a tiny window), nor one too
            // small to open with.
            if crate::session::clamp_size(w, h).0 <= w + 1.0 && crate::session::clamp_size(w, h).1 <= h + 1.0 {
                self.shared.set_editor_size(w, h);
            }
        }
        self.ctx.request_redraw();
        Ok(())
    }

    fn on_timer(&self, timer: &TimerHandle) {
        if self.timer.borrow().as_ref() != Some(timer) {
            return;
        }
        // The setting can change in another instance too, or by hand.
        self.shared.tell_pedal_cc();
        let mut ui = self.ui.borrow_mut();
        let hits = self.shared.hits_seen();
        let generation = self.shared.generation.load(Ordering::Relaxed);
        let stats_ready = ui.incoming.lock().map(|s| s.is_some()).unwrap_or(false);
        let sparkling = ui.cheer_started.is_some_and(|t| t.elapsed() < CHEER_ANIMATION + Duration::from_millis(100));
        if ui.watch.tick() {
            ui.update_shown = ui.watch.shown();
            self.ctx.request_redraw();
        }
        let recent = self.shared.recent_seq();
        let recent_changed = recent != ui.seen_recent;
        if recent_changed {
            ui.seen_recent = recent;
            self.on_recent_hit(&mut ui);
        }
        // Ignored hits matter only where the monitor or a learn dialog shows them.
        let recent_shown = recent_changed && (ui.view == View::Kit || !matches!(ui.overlay, Overlay::None));
        if hits != ui.seen_hits || generation != ui.seen_generation || stats_ready || recent_shown || sparkling {
            ui.seen_hits = hits;
            ui.seen_generation = generation;
            self.ctx.request_redraw();
        }
    }

    fn on_event(&self, event: Event) -> EventStatus {
        let (scale, _, _) = self.layout();
        let mut ui = self.ui.borrow_mut();
        let ui = &mut *ui;
        match event {
            Event::Mouse(MouseEvent::CursorMoved { position, .. }) => {
                ui.mouse = (position.x as f32 / scale, position.y as f32 / scale);
                self.update_cursor(ui);
                if Self::hover_state(ui) != ui.drawn_hover {
                    self.ctx.request_redraw();
                }
                EventStatus::Captured
            }
            Event::Mouse(MouseEvent::CursorLeft) => {
                ui.mouse = (-1.0, -1.0);
                self.ctx.request_redraw();
                EventStatus::Captured
            }
            Event::Mouse(MouseEvent::ButtonPressed { button: MouseButton::Left, .. }) => {
                if let Some((_, action)) = ui.regions.iter().rev().find(|(r, _)| r.contains(ui.mouse)).cloned() {
                    self.act(ui, action);
                    self.ctx.request_redraw();
                }
                EventStatus::Captured
            }
            Event::Mouse(MouseEvent::WheelScrolled { delta, .. }) => {
                if matches!(ui.overlay, Overlay::None) && ui.view == View::Kit {
                    let dy = match delta {
                        ScrollDelta::Lines { y, .. } => y,
                        ScrollDelta::Pixels { y, .. } => y / 30.0,
                    };
                    if dy < 0.0 {
                        ui.kit_scroll += 1;
                    } else if dy > 0.0 {
                        ui.kit_scroll = ui.kit_scroll.saturating_sub(1);
                    }
                    self.ctx.request_redraw();
                }
                if let Overlay::Profiles { scroll } = &mut ui.overlay {
                    let dy = match delta {
                        ScrollDelta::Lines { y, .. } => y,
                        ScrollDelta::Pixels { y, .. } => y / 30.0,
                    };
                    if dy < 0.0 {
                        *scroll += 1;
                    } else if dy > 0.0 {
                        *scroll = scroll.saturating_sub(1);
                    }
                    self.ctx.request_redraw();
                }
                EventStatus::Captured
            }
            Event::Keyboard(ev) => {
                if self.on_key(ui, &ev) {
                    self.ctx.request_redraw();
                    EventStatus::Captured
                } else {
                    EventStatus::Ignored
                }
            }
            _ => EventStatus::Ignored,
        }
    }
}

/// Works out the stats and the history of a profile, with its unsaved minutes if it's the one that's
/// recording. `pace_cache` and `history_cache` keep
/// what changes slowly.
#[allow(clippy::too_many_arguments)]
fn load(shared: &Shared, profile: &str, query: Query, audio: bool, pace_cache: &Mutex<PaceCache>, history_cache: &Mutex<HistoryCache>) -> Loaded {
    let mut tries = 3;
    loop {
        let (recording, mut pending, mark) = shared.unsaved();
        if recording != profile {
            pending.clear();
        }
        let now = crate::store::now_minute();
        let cached = pace_cache.lock().unwrap().clone();
        let pace = match cached {
            // An audio profile logs seconds, so 60 make a full minute.
            _ if audio => Some(60.0),
            Some((p, at, pace)) if p == profile && now - at < PACE_MAX_AGE => pace,
            _ => {
                let pace = stats::pace(shared.store(), profile, &pending);
                *pace_cache.lock().unwrap() = Some((profile.to_string(), now, pace));
                pace
            }
        };
        let s = stats::compute(shared.store(), profile, query, &pending, pace);
        let cached = history_cache.lock().unwrap().clone().filter(|(p, at, _)| *p == profile && at.elapsed() < HISTORY_MAX_AGE);
        let history = match &cached {
            Some((_, _, h)) => Arc::clone(h),
            None => Arc::new(History::compute(shared.store(), profile, &pending, pace)),
        };
        // An autosave just now can put the unsaved minutes in the logs too: look again.
        tries -= 1;
        if tries > 0 && !shared.still_unsaved(mark) {
            continue;
        }
        if cached.is_none() {
            *history_cache.lock().unwrap() = Some((profile.to_string(), Instant::now(), Arc::clone(&history)));
        }
        return (s, history);
    }
}

/// The profiles, and whether each is an audio profile.
fn list_profiles(shared: &Shared) -> Vec<(String, bool)> {
    let store = shared.store();
    store.list_profiles().into_iter().map(|n| {
        let audio = Kit::load(&store.profile_dir(&n)).is_audio();
        (n, audio)
    }).collect()
}

/// Seconds as a running clock: "0:04:09", "12:30:00", "1,204:00:13".
pub fn clock(seconds: u64) -> String {
    format!("{}:{:02}:{:02}", commas(seconds / 3600), seconds / 60 % 60, seconds % 60)
}

/// Seconds as "45 s" under a minute, else as a duration ("3 h 05 min").
pub fn seconds_text(seconds: u64) -> String {
    if seconds < 60 { format!("{seconds} s") } else { theme::duration(seconds as f64 / 60.0) }
}

/// Fits the 800 × 450 layout into a `w` × `h` window: (scale, layout width, layout height). The
/// scale makes 800 × 450 fit; the layout then fills the window, wider or taller than that.
fn fit(w: f32, h: f32) -> (f32, f32, f32) {
    let scale = (w / WIDTH as f32).min(h / HEIGHT as f32).max(0.01);
    (scale, (w / scale).max(WIDTH as f32), (h / scale).max(HEIGHT as f32))
}

fn write_png(path: &std::path::Path, w: u32, h: u32, rgba: &[u8]) {
    // Minimal PNG writer (stored zlib blocks), so the plugin needs no image crate.
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    }
    let mut raw = Vec::with_capacity(((w * 4 + 1) * h) as usize);
    for row in rgba.chunks((w * 4) as usize) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push((i == blocks.len() - 1) as u8);
        z.extend_from_slice(&(b.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut bsum) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        bsum = (bsum + a) % 65521;
    }
    z.extend_from_slice(&((bsum << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    let _ = std::fs::write(path, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_loaded_during_an_autosave_count_nothing_twice() {
        let dir = std::env::temp_dir().join(format!("modometer-ui-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = Shared::new(crate::store::Store::new(dir.clone()));
        let now = crate::store::now_minute() as u32;
        let query = Query { span: Span::All, offset: 0 };
        for round in 1..=12u64 {
            // A few hundred unsaved minutes, saved while the stats load.
            (0..300).for_each(|k| shared.record_hit(now - 400 + k, 38, 90));
            let start = std::sync::Barrier::new(2);
            let (stats, history) = std::thread::scope(|s| {
                s.spawn(|| {
                    start.wait();
                    shared.save();
                });
                start.wait();
                load(&shared, crate::store::DEFAULT_PROFILE, query, false, &Mutex::new(None), &Mutex::new(None))
            });
            assert_eq!(stats.total, round * 300);
            assert_eq!(history.days.values().sum::<u64>(), round * 300);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stats_of_another_profile_leave_the_recording_one_alone() {
        let dir = std::env::temp_dir().join(format!("modometer-ui-other-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = Shared::new(crate::store::Store::new(dir.clone()));
        let now = crate::store::now_minute() as u32;
        let query = Query { span: Span::All, offset: 0 };
        let (pace, history) = (Mutex::new(None), Mutex::new(None));
        let total = |profile: &str| {
            let (stats, history) = load(&shared, profile, query, false, &pace, &history);
            assert_eq!(history.days.values().sum::<u64>(), stats.total);
            stats.total
        };
        shared.create_profile("Drums").unwrap();
        (0..7).for_each(|_| shared.record_hit(now, 38, 90));
        shared.create_profile("Keys").unwrap();
        // Unsaved notes belong to the recording profile only.
        (0..3).for_each(|_| shared.record_hit(now, 60, 90));
        assert_eq!((total("Drums"), total("Keys"), total("Drums")), (7, 3, 7));
        assert_eq!(shared.profile_name(), "Keys");
        shared.record_hit(now, 60, 90);
        shared.save();
        assert_eq!((total("Drums"), shared.snapshot().total), (7, 4));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fit_fills_the_window() {
        assert_eq!(super::fit(800.0, 450.0), (1.0, 800.0, 450.0));
        assert_eq!(super::fit(1600.0, 900.0), (2.0, 800.0, 450.0));
        assert_eq!(super::fit(1000.0, 450.0), (1.0, 1000.0, 450.0));
        assert_eq!(super::fit(800.0, 650.0), (1.0, 800.0, 650.0));
        assert_eq!(super::fit(1600.0, 1800.0), (2.0, 800.0, 900.0));
    }
}
