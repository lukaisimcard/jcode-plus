//! Theme Studio (a Settings view): a gallery of built-in and user themes with swatches, and
//! an editor with live preview, an HSV picker popover, sliders, undo/redo, save/revert,
//! export (file, TOML, share code) and import (file, clipboard, drag and drop).
//!
//! Disk and parsing work only happens on explicit actions (or on the scan thread started on
//! window focus); drawing only reads the cached store and the profile.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use winit::event::{KeyEvent, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::WindowId;

use alacritty_terminal::event::Event as TerminalEvent;

use crate::display::color::Rgb;
use crate::display::{OverlayRect, OverlayTextLine, WorkspaceRenderOverlay};
use crate::event::{Event, EventType};
use crate::workspace::chrome::{ellipsize, fill, mix, rounded_outline, rounded_rect};
use crate::workspace::info_pane::InfoKind;
use crate::workspace::layout::PaneRect;
use crate::workspace::projects::PickSlot;
use crate::workspace::theme::{StudioPalette, StudioProfile, StudioThemeId};
use crate::workspace::theme_custom::{self as tc, ActiveTheme, KEYS, KeyDef, Kind, Source, ThemeDef, ThemeEntry, Val};
use crate::workspace::{PaneKind, Workspace, WorkspaceInputResult};

const UNDO_CAP: usize = 200;
/// Edits of the same key closer than this merge into one undo step (drags, held arrows).
const COALESCE: Duration = Duration::from_millis(1000);

/// `KEYS` indices shown in the editor (`meta.base` is shown in the title instead).
fn edit_keys() -> &'static [usize] {
    static K: OnceLock<Vec<usize>> = OnceLock::new();
    K.get_or_init(|| {
        KEYS.iter()
            .enumerate()
            .filter(|(_, k)| !(k.section == "meta" && k.key == "base"))
            .map(|(i, _)| i)
            .collect()
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Btn {
    Apply,
    Edit,
    Import,
    Paste,
    Folder,
    Reload,
    Export,
    CopyToml,
    CopyShare,
    Rename,
    Delete,
    Save,
    Revert,
    Undo,
    Redo,
    Close,
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Theme(usize),
    Btn(Btn),
    Row(usize),
    Value(usize),
    Swatch(usize),
    Slider(usize),
    Toggle(usize),
    Auto(usize),
    PickSv,
    PickHue,
    PickPanel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Tone {
    #[default]
    Info,
    Ok,
    Err,
}

#[derive(Clone, Debug, PartialEq)]
enum Confirm {
    Delete(PathBuf, String),
    Discard,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    Sv,
    Hue,
    Slider(usize, PaneRect),
}

/// The profile's theme before the editor started previewing, restored on close.
#[derive(Clone, Debug)]
struct Restore {
    theme: StudioThemeId,
    name: Option<String>,
    custom: ActiveTheme,
}

impl Restore {
    fn of(p: &StudioProfile) -> Self {
        Self { theme: p.theme, name: p.theme_name.clone(), custom: p.custom.clone() }
    }

    fn apply(self, p: &mut StudioProfile) {
        p.theme = self.theme;
        p.theme_name = self.name;
        p.custom = self.custom;
    }
}

#[derive(Clone, Debug)]
struct Picker {
    key: usize,
    h: f32,
    s: f32,
    v: f32,
    orig: Rgb,
    panel: PaneRect,
    sv: PaneRect,
    hue: PaneRect,
}

impl Picker {
    fn new(key: usize, c: Rgb) -> Self {
        let (h, s, v) = tc::to_hsv(c);
        let z = PaneRect::new(0.0, 0.0, 0.0, 0.0);
        Self { key, h, s, v, orig: c, panel: z, sv: z, hue: z }
    }

    fn color(&self) -> Rgb {
        tc::from_hsv(self.h, self.s, self.v)
    }

    /// Update from a pointer position inside the SV square or hue bar.
    fn set_from(&mut self, part: Drag, px: f32, py: f32) {
        match part {
            Drag::Sv => {
                let r = self.sv;
                self.s = ((px - r.x) / r.width.max(1.0)).clamp(0.0, 1.0);
                self.v = 1.0 - ((py - r.y) / r.height.max(1.0)).clamp(0.0, 1.0);
            },
            Drag::Hue => {
                let r = self.hue;
                self.h = ((py - r.y) / r.height.max(1.0)).clamp(0.0, 0.9999) * 360.0;
            },
            Drag::Slider(..) => {},
        }
    }
}

/// One open editing session.
struct Editor {
    draft: ThemeDef,
    saved: ThemeDef,
    path: Option<PathBuf>,
    undo: Vec<ThemeDef>,
    redo: Vec<ThemeDef>,
    last: Option<(usize, Instant)>,
    sel: usize,
    scroll: usize,
    input: Option<(usize, String)>,
    picker: Option<Picker>,
    drag: Option<Drag>,
    restore: Restore,
}

impl Editor {
    fn new(draft: ThemeDef, path: Option<PathBuf>, restore: Restore) -> Self {
        Self {
            saved: draft.clone(),
            draft,
            path,
            undo: Vec::new(),
            redo: Vec::new(),
            last: None,
            sel: 0,
            scroll: 0,
            input: None,
            picker: None,
            drag: None,
            restore,
        }
    }

    fn dirty(&self) -> bool {
        !self.draft.same_values(&self.saved)
    }

    fn sel_key(&self) -> usize {
        let keys = edit_keys();
        keys[self.sel.min(keys.len() - 1)]
    }

    /// Set one key. Returns true when the draft changed.
    fn apply(&mut self, key: usize, val: Val, now: Instant) -> bool {
        let k = &KEYS[key];
        let mut next = self.draft.clone();
        (k.set)(&mut next, val);
        if k.section == "ui" && k.key == "accent" && self.draft.palette.border_focus == self.draft.palette.accent {
            next.palette.border_focus = next.palette.accent;
        }
        if k.section == "ui" && k.key == "pane_bg" {
            next.palette.is_light = tc::luminance(next.palette.pane_bg) > 0.5;
        }
        if next.same_values(&self.draft) {
            return false;
        }
        let merge = self.last.is_some_and(|(k0, t)| k0 == key && now.saturating_duration_since(t) < COALESCE);
        if !merge {
            self.undo.push(self.draft.clone());
            if self.undo.len() > UNDO_CAP {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last = Some((key, now));
        next.bump();
        self.draft = next;
        true
    }

    fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else { return false };
        self.redo.push(std::mem::replace(&mut self.draft, prev));
        self.draft.bump();
        self.last = None;
        true
    }

    fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else { return false };
        self.undo.push(std::mem::replace(&mut self.draft, next));
        self.draft.bump();
        self.last = None;
        true
    }

    fn revert(&mut self) -> bool {
        if !self.dirty() {
            return false;
        }
        self.undo.push(self.draft.clone());
        self.redo.clear();
        self.draft = self.saved.clone();
        self.draft.bump();
        self.last = None;
        true
    }

    fn move_sel(&mut self, d: isize) {
        let n = edit_keys().len() as isize;
        self.sel = (self.sel as isize + d).clamp(0, n - 1) as usize;
    }
}

enum PickKind {
    Import,
    Export(String),
}

struct PendingPick {
    kind: PickKind,
    slot: PickSlot,
}

/// Theme Studio view state.
#[derive(Default)]
pub struct ThemeStudioUi {
    selected: usize,
    scroll: usize,
    status: String,
    tone: Tone,
    zones: Vec<(PaneRect, Hit)>,
    view_rect: Option<PaneRect>,
    editor: Option<Editor>,
    pending: Option<PendingPick>,
    rename: Option<String>,
    confirm: Option<Confirm>,
    seen_gen: u64,
}

impl ThemeStudioUi {
    fn say(&mut self, msg: impl Into<String>, tone: Tone) {
        self.status = msg.into();
        self.tone = tone;
    }
}

fn hit_at(zones: &[(PaneRect, Hit)], px: f32, py: f32) -> Option<(PaneRect, Hit)> {
    zones.iter().rev().find(|(r, _)| r.contains(px, py)).copied()
}

fn wake(proxy: &EventLoopProxy<Event>, window_id: WindowId) -> impl FnOnce() + Send + 'static {
    let proxy = proxy.clone();
    move || {
        let _ = proxy.send_event(Event::new(EventType::Terminal(TerminalEvent::Wakeup), window_id));
    }
}

/// Whether a dropped file looks like a theme.
pub fn is_theme_path(path: &Path) -> bool {
    path.file_name().is_some_and(|f| f.to_string_lossy().to_ascii_lowercase().ends_with(tc::EXT))
}

fn val_text(k: &KeyDef, v: &Val) -> String {
    match v {
        Val::Color(c) | Val::Opt(Some(c)) => tc::hex(*c),
        Val::Opt(None) => "auto".into(),
        Val::Num(n) => match k.kind {
            Kind::Num { int: true, .. } => format!("{}", n.round() as i64),
            _ if k.section == "font" && *n <= 0.0 => "keep".into(),
            _ => format!("{n:.2}"),
        },
        Val::Bool(b) => (if *b { "On" } else { "Off" }).into(),
        Val::Text(s) => s.clone(),
    }
}

/// Parse inline editor input for `k`.
fn parse_input(k: &KeyDef, s: &str) -> Result<Val, String> {
    let t = s.trim();
    match k.kind {
        Kind::Color => tc::parse_color(t).map(|(c, _)| Val::Color(c)),
        Kind::OptColor if t.is_empty() || t.eq_ignore_ascii_case("auto") => Ok(Val::Opt(None)),
        Kind::OptColor => tc::parse_color(t).map(|(c, _)| Val::Opt(Some(c))),
        Kind::Num { min, max, int, .. } => {
            let n: f32 = t.parse().map_err(|_| format!("enter a number from {min} to {max}"))?;
            if !n.is_finite() || n < min || n > max {
                return Err(format!("{n} is out of range ({min} to {max})"));
            }
            Ok(Val::Num(if int { n.round() } else { n }))
        },
        Kind::Bool => match t.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" | "1" => Ok(Val::Bool(true)),
            "off" | "false" | "no" | "0" => Ok(Val::Bool(false)),
            _ => Err("enter on or off".into()),
        },
        Kind::Text if t.chars().count() > 200 => Err("text is longer than 200 characters".into()),
        Kind::Text => Ok(Val::Text(t.to_string())),
    }
}

fn slider_frac(kind: Kind, v: f32) -> f32 {
    match kind {
        Kind::Num { min, max, .. } if max > min => ((v - min) / (max - min)).clamp(0.0, 1.0),
        _ => 0.0,
    }
}

fn slider_value(kind: Kind, frac: f32) -> f32 {
    match kind {
        Kind::Num { min, max, step, .. } => {
            let raw = min + frac.clamp(0.0, 1.0) * (max - min);
            let snapped = min + ((raw - min) / step.max(1e-6)).round() * step;
            // Round away float noise so files read 0.34, not 0.34000003.
            ((snapped * 1000.0).round() / 1000.0).clamp(min, max)
        },
        _ => 0.0,
    }
}

fn nudge_num(kind: Kind, v: f32, dir: f32, big: bool) -> f32 {
    match kind {
        Kind::Num { min, max, step, .. } => {
            let n = v + dir * step * if big { 5.0 } else { 1.0 };
            ((n * 1000.0).round() / 1000.0).clamp(min, max)
        },
        _ => v,
    }
}

/// Nudge a color value (`Opt(None)` starts from what `auto` resolves to).
fn nudge_color(d: &ThemeDef, k: &KeyDef, f: impl Fn(Rgb) -> Rgb) -> Option<Val> {
    let c = tc::effective_color(d, k)?;
    Some(match k.kind {
        Kind::OptColor => Val::Opt(Some(f(c))),
        _ => Val::Color(f(c)),
    })
}

fn color_val(k: &KeyDef, c: Rgb) -> Val {
    if k.kind == Kind::OptColor { Val::Opt(Some(c)) } else { Val::Color(c) }
}

// ---------------------------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Geo {
    cw: f32,
    ch: f32,
    row_h: f32,
    cap_h: f32,
}

impl Geo {
    fn ty(&self, y: f32) -> f32 {
        (y + (self.row_h - self.ch) * 0.5).round()
    }

    fn cy(&self, y: f32) -> f32 {
        (y + (self.row_h - self.cap_h) * 0.5).round()
    }

    fn cells(&self, w: f32) -> usize {
        (w / self.cw.max(1.0)).floor().max(0.0) as usize
    }

    fn cap_w(&self, s: &str) -> f32 {
        ((s.chars().count() + 2) as f32 * self.cw).round()
    }

    fn px(&self, cells: usize) -> f32 {
        (cells as f32 * self.cw).round()
    }
}

fn push_text(text: &mut Vec<OverlayTextLine>, x: f32, y: f32, s: String, fg: Rgb, bg: Rgb) {
    if !s.is_empty() {
        text.push(OverlayTextLine { x: x.round(), y: y.round(), text: s, fg, bg });
    }
}

/// Text segment; returns the x after it.
fn seg(text: &mut Vec<OverlayTextLine>, g: &Geo, x: f32, y: f32, s: &str, fg: Rgb, bg: Rgb) -> f32 {
    push_text(text, x, y, s.to_string(), fg, bg);
    x + g.px(s.chars().count())
}

fn swatch(rects: &mut Vec<OverlayRect>, r: PaneRect, c: Rgb, border: Rgb) {
    rounded_outline(rects, r, border, c);
}

/// Remove text under a popup (the renderer draws all rects before all text).
fn occlude(text: &mut Vec<OverlayTextLine>, r: PaneRect, cw: f32, ch: f32) {
    text.retain(|t| {
        let w = t.text.chars().count() as f32 * cw;
        !(t.x < r.x + r.width && t.x + w > r.x && t.y < r.y + r.height && t.y + ch > r.y)
    });
}

struct Toolbar<'a> {
    rects: &'a mut Vec<OverlayRect>,
    text: &'a mut Vec<OverlayTextLine>,
    zones: &'a mut Vec<(PaneRect, Hit)>,
    g: Geo,
    pal: &'a StudioPalette,
}

impl Toolbar<'_> {
    fn button(&mut self, x: f32, y: f32, label: &str, hit: Hit, enabled: bool, strong: bool) -> PaneRect {
        let g = self.g;
        let pal = self.pal;
        let b = PaneRect::new(x.round(), g.cy(y), g.cap_w(label), g.cap_h);
        let (border, bg, fg) = if !enabled {
            (mix(pal.border, pal.pane_bg, 0.4), pal.pane_bg, pal.text_faint())
        } else if strong {
            (pal.accent, mix(pal.pane_bg, pal.accent, 0.3), pal.text_primary)
        } else {
            (pal.border, pal.pill_bg, pal.text_primary)
        };
        rounded_outline(self.rects, b, border, bg);
        push_text(self.text, b.x + g.cw, g.ty(y), label.into(), fg, bg);
        if enabled {
            self.zones.push((b, hit));
        }
        b
    }

    /// Lay buttons out left to right, wrapping onto new rows. Returns the y below them.
    fn row(&mut self, x0: f32, x1: f32, mut y: f32, items: &[(&str, Btn, bool, bool)]) -> f32 {
        let gap = (self.g.cw * 0.5).round().max(4.0);
        let mut x = x0;
        for &(label, btn, enabled, strong) in items {
            let w = self.g.cap_w(label);
            if x > x0 && x + w > x1 {
                x = x0;
                y += self.g.row_h;
            }
            self.button(x, y, label, Hit::Btn(btn), enabled, strong);
            x += w + gap;
        }
        y + self.g.row_h
    }
}

// ---------------------------------------------------------------------------------------------
// Workspace integration
// ---------------------------------------------------------------------------------------------

impl Workspace {
    fn themes_view_focused(&self) -> bool {
        matches!(self.active_pane().map(|p| &p.kind), Some(PaneKind::Info(i)) if i.kind == InfoKind::Themes)
    }

    /// Open (or focus) the Theme Studio view with the active theme selected.
    pub fn open_theme_studio(&mut self) {
        tc::ensure_scanned();
        self.themes.seen_gen = tc::generation();
        let label = self.profile.theme_label().to_string();
        if let Some(i) = tc::entries().iter().position(|e| e.name.eq_ignore_ascii_case(&label)) {
            if self.themes.editor.is_none() {
                self.themes.selected = i;
            }
        }
        let snap = self.info_snapshot();
        self.open_or_focus_info_tab(InfoKind::Themes, &snap);
    }

    fn themes_selected_entry(&self) -> Option<ThemeEntry> {
        let all = tc::entries();
        all.get(self.themes.selected.min(all.len().saturating_sub(1))).cloned()
    }

    /// Persist only the active theme to studio.toml (other unsaved studio tweaks stay live).
    fn themes_persist(&mut self) {
        let mut on_disk = StudioProfile::load_or_default();
        on_disk.theme = self.profile.theme;
        on_disk.theme_name = self.profile.theme_name.clone();
        on_disk.custom = self.profile.custom.clone();
        if let Err(err) = on_disk.save() {
            log::warn!("failed to save theme choice: {err}");
            self.themes.say(format!("Theme applied, but studio.toml could not be saved: {err}"), Tone::Err);
        }
    }

    fn themes_apply_entry(&mut self, e: &ThemeEntry) {
        if let Some(err) = &e.error {
            self.themes.say(format!("{} cannot be applied: {}", e.name, first_line(err)), Tone::Err);
            return;
        }
        match &e.source {
            Source::Builtin(id) => self.profile.set_builtin_theme(*id),
            Source::User(_) => self.profile.set_custom_theme(e.def.clone()),
        }
        self.profile_dirty = true;
        self.themes.say(format!("Applied \"{}\"", e.name), Tone::Ok);
        self.themes_persist();
    }

    /// Show the editor's draft everywhere (once per edit, never per frame).
    fn themes_preview(&mut self) {
        let Some(ed) = &self.themes.editor else { return };
        self.profile.set_custom_theme(Arc::new(ed.draft.clone()));
        self.profile_dirty = true;
    }

    fn themes_edit(&mut self, key: usize, val: Val) {
        let Some(ed) = self.themes.editor.as_mut() else { return };
        if ed.apply(key, val, Instant::now()) {
            self.themes_preview();
        }
    }

    fn themes_open_editor(&mut self) {
        let Some(e) = self.themes_selected_entry() else { return };
        if let Some(err) = &e.error {
            self.themes.say(
                format!("Fix this file first (Open folder): {}", first_line(err)),
                Tone::Err,
            );
            return;
        }
        let restore = Restore::of(&self.profile);
        let (draft, path) = match &e.source {
            Source::Builtin(id) => {
                let mut d = (*e.def).clone();
                d.name = tc::unique_name(&format!("{} Custom", id.name()), &|n| tc::name_taken(n, None));
                d.base = Some(id.name().to_string());
                d.author.clear();
                d.description = format!("Based on {}", id.name());
                (d, None)
            },
            Source::User(p) => ((*e.def).clone(), Some(p.clone())),
        };
        let is_new = path.is_none();
        self.themes.editor = Some(Editor::new(draft, path, restore));
        self.themes.confirm = None;
        self.themes.rename = None;
        self.themes_preview();
        let note = if self.profile.accent.rgb().is_some() {
            "  \u{00b7}  Settings > Accent Color overrides the accent while it is not \"Theme\""
        } else {
            ""
        };
        if is_new {
            self.themes.say(format!("New copy of \"{}\": changes preview live, Ctrl+S saves it{note}", e.name), Tone::Info);
        } else {
            self.themes.say(format!("Editing \"{}\": changes preview live, Ctrl+S saves{note}", e.name), Tone::Info);
        }
    }

    fn themes_save(&mut self) {
        let Some(ed) = self.themes.editor.as_mut() else { return };
        let name = ed.draft.name.trim().to_string();
        if name.is_empty() {
            self.themes.say("Give the theme a name before saving", Tone::Err);
            return;
        }
        if tc::name_taken(&name, ed.path.as_deref()) {
            self.themes.say(format!("\"{name}\" is already used by another theme. Pick another name"), Tone::Err);
            return;
        }
        ed.draft.name = name;
        match tc::save_user_theme(&ed.draft, ed.path.as_deref()) {
            Ok(path) => {
                ed.path = Some(path.clone());
                let entry = tc::entries().iter().find(|e| e.path() == Some(path.as_path())).cloned();
                let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                match entry {
                    Some(e) if e.error.is_none() => {
                        ed.saved = (*e.def).clone();
                        ed.draft = ed.saved.clone();
                        self.profile.set_custom_theme(e.def.clone());
                        self.profile_dirty = true;
                        let ed = self.themes.editor.as_mut().expect("editor");
                        ed.restore = Restore::of(&self.profile);
                        self.themes.seen_gen = tc::generation();
                        if let Some(i) = tc::entries().iter().position(|x| x.path() == Some(path.as_path())) {
                            self.themes.selected = i;
                        }
                        self.themes.say(format!("Saved to themes/{file}"), Tone::Ok);
                        self.themes_persist();
                    },
                    Some(e) => {
                        let err = e.error.unwrap_or_default();
                        self.themes.say(format!("Saved, but the file did not load back: {}", first_line(&err)), Tone::Err);
                    },
                    None => self.themes.say(format!("Saved themes/{file}, but it was not found on reload"), Tone::Err),
                }
            },
            Err(err) => self.themes.say(format!("Could not save: {err}"), Tone::Err),
        }
    }

    /// Leave the editor. Unsaved drafts ask first unless `force`.
    fn themes_close_editor(&mut self, force: bool) {
        let Some(ed) = &self.themes.editor else { return };
        if !force && ed.dirty() && ed.path.is_some() || !force && ed.path.is_none() && !ed.undo.is_empty() {
            self.themes.confirm = Some(Confirm::Discard);
            return;
        }
        let ed = self.themes.editor.take().expect("editor");
        let was_dirty = ed.dirty() || ed.path.is_none();
        ed.restore.apply(&mut self.profile);
        self.profile_dirty = true;
        self.themes.confirm = None;
        if was_dirty && ed.path.is_none() {
            self.themes.say("Discarded the unsaved copy", Tone::Info);
        } else if was_dirty {
            self.themes.say("Discarded unsaved changes", Tone::Info);
        }
        self.themes_refresh_active();
    }

    fn themes_paste(&mut self) {
        match tc::clipboard_text() {
            Some(t) if !t.trim().is_empty() => self.themes_import_text(&t, "clipboard"),
            _ => self.themes.say("The clipboard has no text to import", Tone::Err),
        }
    }

    /// Install a theme from TOML or a share code and apply it.
    fn themes_import_text(&mut self, text: &str, from: &str) {
        let parsed = match tc::import_text(text) {
            Ok(p) => p,
            Err(err) => {
                self.themes.say(format!("Import from {from} failed: {}", first_line(&err)), Tone::Err);
                return;
            },
        };
        match tc::install(parsed.def) {
            Ok(entry) => {
                self.themes.seen_gen = tc::generation();
                if let Some(i) = tc::entries().iter().position(|e| e.path() == entry.path()) {
                    self.themes.selected = i;
                }
                let name = entry.name.clone();
                if self.themes.editor.is_none() {
                    self.themes_apply_entry(&entry);
                }
                let warn = match parsed.warnings.len() {
                    0 => String::new(),
                    1 => format!(" (note: {})", parsed.warnings[0]),
                    n => format!(" ({n} notes, first: {})", parsed.warnings[0]),
                };
                self.themes.say(format!("Imported \"{name}\" from {from}{warn}"), Tone::Ok);
            },
            Err(err) => self.themes.say(format!("Import failed: {err}"), Tone::Err),
        }
    }

    fn themes_import_file(&mut self, path: &Path) {
        let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        match path.metadata() {
            Ok(m) if m.len() > 256 * 1024 => {
                self.themes.say(format!("{file} is larger than 256 KB"), Tone::Err);
                return;
            },
            Err(e) => {
                self.themes.say(format!("Cannot read {file}: {e}"), Tone::Err);
                return;
            },
            _ => {},
        }
        match std::fs::read_to_string(path) {
            Ok(src) => self.themes_import_text(&src, &file),
            Err(e) => self.themes.say(format!("Cannot read {file}: {e}"), Tone::Err),
        }
    }

    /// Definition the export / copy actions work on (editor draft or gallery selection).
    fn themes_target(&self) -> Option<ThemeDef> {
        if let Some(ed) = &self.themes.editor {
            return Some(ed.draft.clone());
        }
        self.themes_selected_entry().filter(|e| e.error.is_none()).map(|e| (*e.def).clone())
    }

    fn themes_start_pick(&mut self, export: bool, window_id: WindowId, proxy: &EventLoopProxy<Event>) {
        if self.themes.pending.is_some() {
            self.themes.say("A file dialog is already open", Tone::Info);
            return;
        }
        let (kind, title, file) = if export {
            let Some(def) = self.themes_target() else { return };
            let file = format!("{}{}", tc::slug(&def.name), tc::EXT);
            (PickKind::Export(tc::to_toml(&def, false)), "Export theme", Some(file))
        } else {
            (PickKind::Import, "Import theme", None)
        };
        let slot = tc::pick_file_async(export, title.into(), file, wake(proxy, window_id));
        self.themes.pending = Some(PendingPick { kind, slot });
    }

    fn themes_copy(&mut self, share: bool, clipboard_copy: &mut dyn FnMut(&str)) {
        let Some(def) = self.themes_target() else { return };
        if share {
            let code = tc::share_string(&def);
            clipboard_copy(&code);
            self.themes.say(format!("Copied share code for \"{}\" ({} characters). Paste it in Theme Studio to import", def.name, code.len()), Tone::Ok);
        } else {
            clipboard_copy(&tc::to_toml(&def, false));
            self.themes.say(format!("Copied \"{}\" as TOML", def.name), Tone::Ok);
        }
    }

    fn themes_rename_commit(&mut self) {
        let Some(new) = self.themes.rename.take() else { return };
        let Some(e) = self.themes_selected_entry() else { return };
        let Some(path) = e.path().map(Path::to_path_buf) else { return };
        if new.trim() == e.name {
            return;
        }
        let was_active = self.profile.theme_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&e.name));
        match tc::rename_user_theme(&path, &new) {
            Ok(entry) => {
                self.themes.seen_gen = tc::generation();
                if let Some(i) = tc::entries().iter().position(|x| x.path() == entry.path()) {
                    self.themes.selected = i;
                }
                if was_active {
                    self.profile.set_custom_theme(entry.def.clone());
                    self.profile_dirty = true;
                    self.themes_persist();
                }
                self.themes.say(format!("Renamed to \"{}\"", entry.name), Tone::Ok);
            },
            Err(err) => self.themes.say(format!("Could not rename: {err}"), Tone::Err),
        }
    }

    fn themes_delete(&mut self, path: PathBuf, name: String) {
        let was_active = self.profile.theme_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&name));
        match tc::delete_user_theme(&path) {
            Ok(()) => {
                self.themes.seen_gen = tc::generation();
                if was_active {
                    let root = self.profile.theme;
                    self.profile.set_builtin_theme(root);
                    self.profile_dirty = true;
                    self.themes_persist();
                }
                let n = tc::entries().len();
                self.themes.selected = self.themes.selected.min(n.saturating_sub(1));
                self.themes.say(format!("Deleted \"{name}\""), Tone::Ok);
            },
            Err(err) => self.themes.say(format!("Could not delete: {err}"), Tone::Err),
        }
    }

    /// Re-resolve the active user theme after the store changed. Returns true when the
    /// profile changed.
    fn themes_refresh_active(&mut self) -> bool {
        if self.themes.editor.is_some() {
            return false;
        }
        let Some(name) = self.profile.theme_name.clone() else { return false };
        let Some(e) = tc::lookup(&name) else { return false };
        if self.profile.custom.0.as_ref().is_some_and(|d| Arc::ptr_eq(d, &e.def)) {
            return false;
        }
        self.profile.set_custom_theme(e.def);
        self.profile_dirty = true;
        true
    }

    /// Reload an unmodified editor draft whose file changed on disk.
    fn themes_reload_editor(&mut self) -> bool {
        let Some(ed) = self.themes.editor.as_mut() else { return false };
        let Some(path) = ed.path.clone() else { return false };
        if ed.dirty() {
            return false;
        }
        let Some(e) = tc::entries().iter().find(|e| e.path() == Some(path.as_path())).cloned() else {
            return false;
        };
        if e.error.is_some() || e.def.same_values(&ed.saved) {
            return false;
        }
        ed.saved = (*e.def).clone();
        ed.draft = ed.saved.clone();
        self.themes.say("The file changed on disk and was reloaded", Tone::Info);
        self.themes_preview();
        true
    }

    /// Per-frame poll: store changes (focus re-scan) and finished file dialogs. Cheap when
    /// nothing changed. Returns true when the UI or profile changed.
    pub fn poll_themes(&mut self) -> bool {
        let mut changed = false;
        let generation = tc::generation();
        if generation != self.themes.seen_gen {
            // Only background scans get here (explicit actions sync `seen_gen` themselves).
            log::info!("theme files changed on disk (generation {generation})");
            self.themes.seen_gen = generation;
            if self.themes.editor.is_none() {
                self.themes.say("Theme files changed on disk and were reloaded", Tone::Info);
            }
            changed |= self.themes_refresh_active();
            changed |= self.themes_reload_editor();
            let n = tc::entries().len();
            self.themes.selected = self.themes.selected.min(n.saturating_sub(1));
            changed |= self.themes.view_rect.is_some();
        }
        let done = self.themes.pending.as_ref().and_then(|p| p.slot.lock().ok().and_then(|mut s| s.take()));
        if let Some(result) = done {
            let pending = self.themes.pending.take().expect("pending pick");
            changed = true;
            match (pending.kind, result) {
                (_, None) => {},
                (PickKind::Import, Some(path)) => self.themes_import_file(&path),
                (PickKind::Export(toml), Some(path)) => match std::fs::write(&path, toml) {
                    Ok(()) => self.themes.say(format!("Exported to {}", path.display()), Tone::Ok),
                    Err(e) => self.themes.say(format!("Could not write {}: {e}", path.display()), Tone::Err),
                },
            }
        }
        changed
    }

    /// Window focus: re-scan the themes folder in the background (hot reload).
    pub fn themes_on_focus(&mut self, window_id: WindowId, proxy: &EventLoopProxy<Event>) {
        log::debug!("window focused: re-scanning theme files");
        tc::rescan_async(wake(proxy, window_id));
    }

    /// A `*.jcode-theme.toml` dropped on the window: import and apply it.
    pub fn themes_drop_file(&mut self, path: &Path) -> bool {
        if !is_theme_path(path) {
            return false;
        }
        self.open_theme_studio();
        self.themes_import_file(path);
        true
    }

    // -----------------------------------------------------------------------------------------
    // Keys
    // -----------------------------------------------------------------------------------------

    /// Text input, picker and confirm prompts. Runs before shortcut handling so typed keys
    /// never trigger actions.
    pub(super) fn themes_modal_key(&mut self, key: &KeyEvent, mods: &ModifiersState) -> Option<WorkspaceInputResult> {
        let ui = &self.themes;
        let has_input = ui.editor.as_ref().is_some_and(|e| e.input.is_some() || e.picker.is_some());
        if !(has_input || ui.rename.is_some() || ui.confirm.is_some()) || !self.themes_view_focused() {
            return None;
        }
        let consumed = Some(WorkspaceInputResult::Consumed);
        let named = match &key.logical_key {
            Key::Named(n) => Some(*n),
            _ => None,
        };
        let ch = match &key.logical_key {
            Key::Character(c) => c.to_lowercase(),
            _ => String::new(),
        };

        if let Some(c) = self.themes.confirm.clone() {
            let yes = named == Some(NamedKey::Enter) || ch == "y";
            let no = named == Some(NamedKey::Escape) || ch == "n";
            if yes {
                self.themes.confirm = None;
                match c {
                    Confirm::Delete(path, name) => self.themes_delete(path, name),
                    Confirm::Discard => self.themes_close_editor(true),
                }
            } else if no {
                self.themes.confirm = None;
            }
            return consumed;
        }

        // Shared line-edit handling for rename and inline value input.
        let edit_line = |buf: &mut String, key: &KeyEvent, mods: &ModifiersState| -> Option<bool> {
            match &key.logical_key {
                Key::Named(NamedKey::Enter) => return Some(true),
                Key::Named(NamedKey::Escape) => return Some(false),
                Key::Named(NamedKey::Backspace) => {
                    if mods.control_key() {
                        buf.clear();
                    } else {
                        buf.pop();
                    }
                },
                Key::Character(c) if mods.control_key() && c.eq_ignore_ascii_case("v") => {
                    if let Some(t) = tc::clipboard_text() {
                        let t: String = t.trim().chars().filter(|c| !c.is_control()).collect();
                        buf.push_str(&t);
                    }
                },
                _ if !mods.control_key() && !mods.alt_key() => {
                    if let Some(t) = key.text.as_ref() {
                        let add: String = t.chars().filter(|c| !c.is_control()).collect();
                        if buf.chars().count() + add.chars().count() <= 200 {
                            buf.push_str(&add);
                        }
                    }
                },
                _ => {},
            }
            None
        };

        if let Some(buf) = self.themes.rename.as_mut() {
            match edit_line(buf, key, mods) {
                Some(true) => self.themes_rename_commit(),
                Some(false) => self.themes.rename = None,
                None => {},
            }
            return consumed;
        }

        let ed = self.themes.editor.as_mut()?;
        if let Some((k, buf)) = ed.input.as_mut() {
            let k = *k;
            match edit_line(buf, key, mods) {
                Some(true) => {
                    let text = buf.clone();
                    match parse_input(&KEYS[k], &text) {
                        Ok(v) => {
                            ed.input = None;
                            ed.last = None;
                            self.themes_edit(k, v);
                        },
                        Err(e) => self.themes.say(format!("{}: {e}", KEYS[k].label), Tone::Err),
                    }
                },
                Some(false) => ed.input = None,
                None => {},
            }
            return consumed;
        }

        if let Some(p) = ed.picker.as_mut() {
            let shift = mods.shift_key();
            match named {
                Some(NamedKey::Escape | NamedKey::Enter | NamedKey::Space) => {
                    ed.picker = None;
                    return consumed;
                },
                Some(NamedKey::ArrowLeft) => p.h = (p.h - if shift { 15.0 } else { 3.0 }).rem_euclid(360.0),
                Some(NamedKey::ArrowRight) => p.h = (p.h + if shift { 15.0 } else { 3.0 }).rem_euclid(360.0),
                Some(NamedKey::ArrowUp) if shift => p.s = (p.s + 0.03).min(1.0),
                Some(NamedKey::ArrowDown) if shift => p.s = (p.s - 0.03).max(0.0),
                Some(NamedKey::ArrowUp) => p.v = (p.v + 0.02).min(1.0),
                Some(NamedKey::ArrowDown) => p.v = (p.v - 0.02).max(0.0),
                _ => return consumed,
            }
            let (k, c) = (p.key, p.color());
            self.themes_edit(k, color_val(&KEYS[k], c));
            return consumed;
        }
        None
    }

    /// Browse keys of the Theme Studio view.
    pub(super) fn themes_view_key(
        &mut self,
        key: &KeyEvent,
        mods: &ModifiersState,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
        clipboard_copy: &mut dyn FnMut(&str),
    ) -> Option<WorkspaceInputResult> {
        if !self.themes_view_focused() {
            return None;
        }
        let ctrl = mods.control_key();
        let shift = mods.shift_key();
        let ch = match &key.logical_key {
            Key::Character(c) => c.to_lowercase(),
            _ => String::new(),
        };
        let named = match &key.logical_key {
            Key::Named(n) => Some(*n),
            _ => None,
        };
        // Leave other Ctrl/Alt chords (tab switching, zoom, ...) to the workspace.
        let plain = !ctrl && !mods.alt_key() && !mods.super_key();

        if self.themes.editor.is_some() {
            match (ctrl, ch.as_str(), named) {
                (true, "z", _) if shift => self.themes_redo(),
                (true, "z", _) => self.themes_undo(),
                (true, "y", _) => self.themes_redo(),
                (true, "s", _) => self.themes_save(),
                (true, ..) => return None,
                _ => self.themes_editor_key(named, &ch, shift, plain)?,
            }
            return Some(WorkspaceInputResult::Consumed);
        }

        let n = tc::entries().len();
        let ui = &mut self.themes;
        let mv = |ui: &mut ThemeStudioUi, d: isize| {
            ui.selected = (ui.selected as isize + d).clamp(0, n.saturating_sub(1) as isize) as usize;
        };
        match (ctrl, ch.as_str(), named) {
            (true, "v", _) => self.themes_paste(),
            (true, ..) => return None,
            (_, _, Some(NamedKey::ArrowUp)) => mv(ui, -1),
            (_, _, Some(NamedKey::ArrowDown)) => mv(ui, 1),
            (_, _, Some(NamedKey::PageUp)) => mv(ui, -8),
            (_, _, Some(NamedKey::PageDown)) => mv(ui, 8),
            (_, _, Some(NamedKey::Home)) => ui.selected = 0,
            (_, _, Some(NamedKey::End)) => ui.selected = n.saturating_sub(1),
            (_, _, Some(NamedKey::Enter)) => {
                if let Some(e) = self.themes_selected_entry() {
                    self.themes_apply_entry(&e);
                }
            },
            (_, _, Some(NamedKey::F2)) => self.themes_start_rename(),
            (_, _, Some(NamedKey::F5)) => self.themes_reload(),
            (_, _, Some(NamedKey::Delete)) => self.themes_ask_delete(),
            (_, "e", _) if plain => self.themes_open_editor(),
            (_, "i", _) if plain => self.themes_start_pick(false, window_id, proxy),
            (_, "x", _) if plain => self.themes_start_pick(true, window_id, proxy),
            (_, "c", _) if plain => self.themes_copy(true, clipboard_copy),
            (_, "t", _) if plain => self.themes_copy(false, clipboard_copy),
            (_, "o", _) if plain => self.themes_open_folder(),
            _ if plain => {},
            _ => return None,
        }
        Some(WorkspaceInputResult::Consumed)
    }

    /// Editor browse keys. `None` lets the key through.
    fn themes_editor_key(&mut self, named: Option<NamedKey>, ch: &str, shift: bool, plain: bool) -> Option<()> {
        let ed = self.themes.editor.as_mut()?;
        let k = ed.sel_key();
        let kd = &KEYS[k];
        let cur = (kd.get)(&ed.draft);
        let mut edit: Option<Val> = None;
        match named {
            Some(NamedKey::ArrowUp) => ed.move_sel(-1),
            Some(NamedKey::ArrowDown) => ed.move_sel(1),
            Some(NamedKey::PageUp) => ed.move_sel(-10),
            Some(NamedKey::PageDown) => ed.move_sel(10),
            Some(NamedKey::Home) => ed.sel = 0,
            Some(NamedKey::End) => ed.sel = edit_keys().len() - 1,
            Some(NamedKey::Escape) => {
                self.themes_close_editor(false);
                return Some(());
            },
            Some(NamedKey::Enter) => match kd.kind {
                Kind::Bool => edit = Some(Val::Bool(!matches!(cur, Val::Bool(true)))),
                _ => {
                    let init = match &cur {
                        Val::Opt(None) => String::new(),
                        v => val_text(kd, v).replace("keep", "0"),
                    };
                    ed.input = Some((k, init));
                },
            },
            Some(NamedKey::Space) => match kd.kind {
                Kind::Bool => edit = Some(Val::Bool(!matches!(cur, Val::Bool(true)))),
                Kind::Color | Kind::OptColor => {
                    if let Some(c) = tc::effective_color(&ed.draft, kd) {
                        ed.picker = Some(Picker::new(k, c));
                        ed.last = None;
                    }
                },
                _ => {},
            },
            Some(NamedKey::ArrowLeft | NamedKey::ArrowRight) => {
                let dir = if named == Some(NamedKey::ArrowRight) { 1.0 } else { -1.0 };
                edit = match (kd.kind, &cur) {
                    (Kind::Color | Kind::OptColor, _) => {
                        let d = dir * if shift { 0.08 } else { 0.02 };
                        nudge_color(&ed.draft, kd, |c| tc::nudge_lightness(c, d))
                    },
                    (Kind::Num { .. }, Val::Num(n)) => Some(Val::Num(nudge_num(kd.kind, *n, dir, shift))),
                    (Kind::Bool, Val::Bool(b)) => Some(Val::Bool(!b)),
                    _ => None,
                };
            },
            Some(NamedKey::Delete) => {
                edit = match kd.kind {
                    Kind::OptColor => Some(Val::Opt(None)),
                    _ => Some((kd.get)(&ed.saved)),
                };
            },
            _ if plain && matches!(kd.kind, Kind::Color | Kind::OptColor) => {
                edit = match ch {
                    "[" => nudge_color(&ed.draft, kd, |c| tc::nudge_hue(c, -6.0)),
                    "]" => nudge_color(&ed.draft, kd, |c| tc::nudge_hue(c, 6.0)),
                    "," => nudge_color(&ed.draft, kd, |c| tc::nudge_saturation(c, -0.04)),
                    "." => nudge_color(&ed.draft, kd, |c| tc::nudge_saturation(c, 0.04)),
                    "#" => {
                        ed.input = Some((k, "#".into()));
                        None
                    },
                    _ => None,
                };
            },
            _ if plain => {},
            _ => return None,
        }
        if let Some(v) = edit {
            self.themes_edit(k, v);
        }
        Some(())
    }

    fn themes_undo(&mut self) {
        let Some(ed) = self.themes.editor.as_mut() else { return };
        ed.picker = None;
        if ed.undo() {
            self.themes_preview();
        } else {
            self.themes.say("Nothing to undo", Tone::Info);
        }
    }

    fn themes_redo(&mut self) {
        let Some(ed) = self.themes.editor.as_mut() else { return };
        ed.picker = None;
        if ed.redo() {
            self.themes_preview();
        } else {
            self.themes.say("Nothing to redo", Tone::Info);
        }
    }

    fn themes_revert(&mut self) {
        let Some(ed) = self.themes.editor.as_mut() else { return };
        ed.picker = None;
        if ed.revert() {
            self.themes_preview();
            self.themes.say("Reverted to the last saved version (Ctrl+Z brings the edits back)", Tone::Info);
        }
    }

    fn themes_start_rename(&mut self) {
        match self.themes_selected_entry() {
            Some(e) if !e.is_builtin() => self.themes.rename = Some(e.name),
            Some(_) => self.themes.say("Built-in themes cannot be renamed. Duplicate it first (E)", Tone::Info),
            None => {},
        }
    }

    fn themes_ask_delete(&mut self) {
        if let Some(e) = self.themes_selected_entry() {
            if let Some(p) = e.path() {
                self.themes.confirm = Some(Confirm::Delete(p.to_path_buf(), e.name.clone()));
            } else {
                self.themes.say("Built-in themes cannot be deleted", Tone::Info);
            }
        }
    }

    fn themes_reload(&mut self) {
        if tc::rescan_blocking() {
            self.poll_themes();
            self.themes.say("Reloaded the themes folder", Tone::Ok);
        } else {
            self.themes.say("No theme files changed", Tone::Info);
        }
    }

    fn themes_open_folder(&mut self) {
        match tc::open_themes_folder() {
            Ok(dir) => self.themes.say(format!("Opened {}", dir.display()), Tone::Info),
            Err(e) => self.themes.say(format!("Could not open the themes folder: {e}"), Tone::Err),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Mouse
    // -----------------------------------------------------------------------------------------

    /// Left press anywhere. The picker popover is modal; returns true when consumed.
    pub(super) fn themes_press(&mut self, px: f32, py: f32) -> bool {
        let Some(ed) = self.themes.editor.as_mut() else { return false };
        let Some(p) = ed.picker.as_mut() else { return false };
        if !p.panel.contains(px, py) {
            ed.picker = None;
            return true;
        }
        let part = if p.sv.contains(px, py) {
            Drag::Sv
        } else if p.hue.contains(px, py) {
            Drag::Hue
        } else {
            return true;
        };
        p.set_from(part, px, py);
        let (k, c) = (p.key, p.color());
        ed.drag = Some(part);
        self.themes_edit(k, color_val(&KEYS[k], c));
        true
    }

    /// Pointer motion while dragging the picker or a slider. Returns true when consumed.
    pub(super) fn themes_motion(&mut self, px: f32, py: f32) -> bool {
        let Some(ed) = self.themes.editor.as_mut() else { return false };
        let Some(drag) = ed.drag else { return false };
        match drag {
            Drag::Sv | Drag::Hue => {
                let Some(p) = ed.picker.as_mut() else {
                    ed.drag = None;
                    return false;
                };
                p.set_from(drag, px, py);
                let (k, c) = (p.key, p.color());
                self.themes_edit(k, color_val(&KEYS[k], c));
            },
            Drag::Slider(k, track) => {
                let v = slider_value(KEYS[k].kind, (px - track.x) / track.width.max(1.0));
                self.themes_edit(k, Val::Num(v));
            },
        }
        true
    }

    /// Left release: ends a drag. Returns true when consumed.
    pub(super) fn themes_release(&mut self) -> bool {
        self.themes.editor.as_mut().and_then(|ed| ed.drag.take()).is_some()
    }

    /// Click inside the Theme Studio view.
    pub(super) fn themes_click(
        &mut self,
        px: f32,
        py: f32,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
        clipboard_copy: &mut dyn FnMut(&str),
    ) {
        let Some((zone, hit)) = hit_at(&self.themes.zones, px, py) else {
            if let Some(ed) = self.themes.editor.as_mut() {
                ed.input = None;
            }
            self.themes.rename = None;
            return;
        };
        if let Some(ed) = self.themes.editor.as_mut() {
            if !matches!(hit, Hit::Value(k) if ed.input.as_ref().is_some_and(|(i, _)| *i == k)) {
                ed.input = None;
            }
        }
        if !matches!(hit, Hit::Btn(Btn::Rename)) {
            self.themes.rename = None;
        }
        let sel_row = |ws: &mut Self, k: usize| {
            if let Some(ed) = ws.themes.editor.as_mut() {
                if let Some(i) = edit_keys().iter().position(|x| *x == k) {
                    ed.sel = i;
                }
            }
        };
        match hit {
            Hit::Theme(i) => {
                if self.themes.selected == i {
                    if let Some(e) = tc::entries().get(i).cloned() {
                        self.themes_apply_entry(&e);
                    }
                }
                self.themes.selected = i;
            },
            Hit::Btn(b) => self.themes_button(b, window_id, proxy, clipboard_copy),
            Hit::Row(k) => sel_row(self, k),
            Hit::Value(k) => {
                sel_row(self, k);
                if let Some(ed) = self.themes.editor.as_mut() {
                    if ed.input.is_none() {
                        let cur = (KEYS[k].get)(&ed.draft);
                        let init = match &cur {
                            Val::Opt(None) => String::new(),
                            v => val_text(&KEYS[k], v).replace("keep", "0"),
                        };
                        ed.input = Some((k, init));
                    }
                }
            },
            Hit::Swatch(k) => {
                sel_row(self, k);
                if let Some(ed) = self.themes.editor.as_mut() {
                    if let Some(c) = tc::effective_color(&ed.draft, &KEYS[k]) {
                        ed.picker = Some(Picker::new(k, c));
                        ed.last = None;
                    }
                }
            },
            Hit::Slider(k) => {
                sel_row(self, k);
                if let Some(ed) = self.themes.editor.as_mut() {
                    ed.drag = Some(Drag::Slider(k, zone));
                    ed.last = None;
                }
                let v = slider_value(KEYS[k].kind, (px - zone.x) / zone.width.max(1.0));
                self.themes_edit(k, Val::Num(v));
            },
            Hit::Toggle(k) => {
                sel_row(self, k);
                if let Some(ed) = &self.themes.editor {
                    let on = matches!((KEYS[k].get)(&ed.draft), Val::Bool(true));
                    self.themes_edit(k, Val::Bool(!on));
                }
            },
            Hit::Auto(k) => {
                sel_row(self, k);
                self.themes_edit(k, Val::Opt(None));
            },
            Hit::PickSv | Hit::PickHue | Hit::PickPanel => {},
        }
    }

    fn themes_button(
        &mut self,
        b: Btn,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
        clipboard_copy: &mut dyn FnMut(&str),
    ) {
        match b {
            Btn::Apply => {
                if let Some(e) = self.themes_selected_entry() {
                    self.themes_apply_entry(&e);
                }
            },
            Btn::Edit => self.themes_open_editor(),
            Btn::Import => self.themes_start_pick(false, window_id, proxy),
            Btn::Paste => self.themes_paste(),
            Btn::Folder => self.themes_open_folder(),
            Btn::Reload => self.themes_reload(),
            Btn::Export => self.themes_start_pick(true, window_id, proxy),
            Btn::CopyToml => self.themes_copy(false, clipboard_copy),
            Btn::CopyShare => self.themes_copy(true, clipboard_copy),
            Btn::Rename => {
                if self.themes.rename.is_some() {
                    self.themes_rename_commit();
                } else {
                    self.themes_start_rename();
                }
            },
            Btn::Delete => self.themes_ask_delete(),
            Btn::Save => self.themes_save(),
            Btn::Revert => self.themes_revert(),
            Btn::Undo => self.themes_undo(),
            Btn::Redo => self.themes_redo(),
            Btn::Close => self.themes_close_editor(false),
            Btn::Yes => {
                if let Some(c) = self.themes.confirm.take() {
                    match c {
                        Confirm::Delete(path, name) => self.themes_delete(path, name),
                        Confirm::Discard => self.themes_close_editor(true),
                    }
                }
            },
            Btn::No => self.themes.confirm = None,
        }
    }

    /// Wheel over the Theme Studio view. Returns true when consumed.
    pub(super) fn themes_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        if !self.themes_view_focused() {
            return false;
        }
        let y = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
        };
        let d = if y > 0.0 {
            -3
        } else if y < 0.0 {
            3
        } else {
            return true;
        };
        match self.themes.editor.as_mut() {
            Some(ed) if ed.picker.is_some() => {
                let p = ed.picker.as_mut().expect("picker");
                p.h = (p.h - d as f32 * 2.0).rem_euclid(360.0);
                let (k, c) = (p.key, p.color());
                self.themes_edit(k, color_val(&KEYS[k], c));
            },
            Some(ed) => ed.move_sel(d),
            None => {
                let n = tc::entries().len();
                let ui = &mut self.themes;
                ui.selected = (ui.selected as isize + d as isize).clamp(0, n.saturating_sub(1) as isize) as usize;
            },
        }
        true
    }

    // -----------------------------------------------------------------------------------------
    // Drawing
    // -----------------------------------------------------------------------------------------

    /// Draw the Theme Studio into `view` (or just reset hit zones when it is not shown).
    pub(super) fn build_theme_studio(
        &mut self,
        view: Option<(PaneRect, bool)>,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        self.themes.zones.clear();
        self.themes.view_rect = view.map(|v| v.0);
        let Some((r, focused)) = view else { return };
        let rects = &mut overlay.rects;
        let text = &mut overlay.text;
        fill(rects, r, pal.pane_bg);
        let row_h = (ch + 8.0).round();
        if r.width < cw * 30.0 || r.height < row_h * 5.0 || cw <= 0.0 {
            return;
        }
        let g = Geo { cw, ch, row_h, cap_h: (ch + 4.0).min(row_h - 2.0).round() };
        if self.themes.editor.is_some() {
            draw_editor(&mut self.themes, r, focused, &g, pal, rects, text);
        } else {
            draw_gallery(&mut self.themes, &self.profile, r, focused, &g, pal, rects, text);
        }
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or(s)
}

fn tone_color(pal: &StudioPalette, tone: Tone) -> Rgb {
    match tone {
        Tone::Info => pal.text_muted,
        Tone::Ok => pal.success,
        Tone::Err => pal.danger,
    }
}

/// Banner row: a message plus optional buttons on the right. Returns the y below it.
#[allow(clippy::too_many_arguments)]
fn banner(
    tb: &mut Toolbar<'_>,
    r: PaneRect,
    y: f32,
    msg: &str,
    color: Rgb,
    highlight: bool,
    buttons: &[(&str, Btn, bool)],
) -> f32 {
    let g = tb.g;
    let pad = g.cw.round();
    let bg = tb.pal.pane_bg;
    let banner_r = PaneRect::new(r.x + pad * 0.5, y + 1.0, r.width - pad, g.row_h - 2.0);
    let banner_bg = if highlight { mix(bg, color, 0.14) } else { bg };
    if highlight {
        rounded_rect(tb.rects, banner_r, banner_bg);
    }
    let mut bx = banner_r.x + banner_r.width - g.cw * 0.5;
    for &(label, btn, strong) in buttons.iter().rev() {
        bx -= g.cap_w(label);
        tb.button(bx, y, label, Hit::Btn(btn), true, strong);
        bx -= 8.0;
    }
    let mx = banner_r.x + g.cw;
    push_text(tb.text, mx, g.ty(y), ellipsize(msg, g.cells(bx - mx - g.cw)), color, banner_bg);
    y + g.row_h
}

#[allow(clippy::too_many_arguments)]
fn draw_gallery(
    ui: &mut ThemeStudioUi,
    profile: &StudioProfile,
    r: PaneRect,
    focused: bool,
    g: &Geo,
    pal: &StudioPalette,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
) {
    let all = tc::entries();
    let n = all.len();
    ui.selected = ui.selected.min(n.saturating_sub(1));
    let sel = all.get(ui.selected).cloned();
    let pad = g.cw.round();
    let bg = pal.pane_bg;

    // Title + hint.
    let mut y = r.y;
    let title = " Theme Studio";
    push_text(text, r.x, g.ty(y), title.into(), if focused { pal.text_primary } else { pal.text_muted }, bg);
    let hint = "Enter applies  \u{00b7}  E edits  \u{00b7}  Ctrl+V imports a share code  \u{00b7}  drop a .jcode-theme.toml file here";
    let hx = r.x + g.px(title.len() + 3);
    push_text(text, hx, g.ty(y), ellipsize(hint, g.cells(r.x + r.width - hx)), pal.text_faint(), bg);
    y += g.row_h;

    let sel_user = sel.as_ref().is_some_and(|e| !e.is_builtin());
    let sel_ok = sel.as_ref().is_some_and(|e| e.error.is_none());
    let edit_label = if sel_user { "Edit" } else { "Duplicate & edit" };
    let rename_label = if ui.rename.is_some() { "Rename: OK" } else { "Rename" };
    let items: [(&str, Btn, bool, bool); 11] = [
        ("Apply", Btn::Apply, sel_ok, true),
        (edit_label, Btn::Edit, sel_ok, false),
        ("Import file...", Btn::Import, ui.pending.is_none(), false),
        ("Paste", Btn::Paste, true, false),
        ("Export...", Btn::Export, sel_ok && ui.pending.is_none(), false),
        ("Copy TOML", Btn::CopyToml, sel_ok, false),
        ("Copy share code", Btn::CopyShare, sel_ok, false),
        (rename_label, Btn::Rename, sel_user, false),
        ("Delete", Btn::Delete, sel_user, false),
        ("Open folder", Btn::Folder, true, false),
        ("Reload", Btn::Reload, true, false),
    ];
    let mut tb = Toolbar { rects, text, zones: &mut ui.zones, g: *g, pal };
    y = tb.row(r.x + pad, r.x + r.width - pad, y, &items);

    // Banner: confirm, rename input, status, or the selection's problems.
    match (&ui.confirm, &ui.rename) {
        (Some(Confirm::Delete(_, name)), _) => {
            let msg = format!("Delete \"{name}\"? The file is removed from the themes folder");
            y = banner(&mut tb, r, y, &msg, pal.danger, true, &[("Delete", Btn::Yes, true), ("Cancel", Btn::No, false)]);
        },
        (_, Some(buf)) => {
            let msg = format!("New name: {buf}_   (Enter renames, Esc cancels)");
            y = banner(&mut tb, r, y, &msg, pal.accent, true, &[]);
        },
        _ => {
            let (msg, color) = if !ui.status.is_empty() {
                (ui.status.clone(), tone_color(pal, ui.tone))
            } else if let Some(err) = sel.as_ref().and_then(|e| e.error.clone()) {
                (format!("Cannot load: {}", first_line(&err)), pal.danger)
            } else if let Some(w) = sel.as_ref().and_then(|e| e.warnings.first().cloned()) {
                (format!("Note: {w}"), pal.warning)
            } else {
                let dir = tc::themes_dir().map(|d| d.display().to_string()).unwrap_or_default();
                (format!("{n} themes  \u{00b7}  user themes live in {dir}"), pal.text_faint())
            };
            y = banner(&mut tb, r, y, &msg, color, false, &[]);
        },
    }
    let Toolbar { rects, text, zones, .. } = tb;
    fill(rects, PaneRect::new(r.x, y - 1.0, r.width, 1.0), pal.border);

    // List with group headers.
    enum Line {
        Head(&'static str),
        Item(usize),
        Empty,
    }
    let mut lines = Vec::with_capacity(n + 3);
    let first_user = all.iter().position(|e| !e.is_builtin());
    lines.push(Line::Head("BUILT-IN THEMES"));
    for i in 0..n {
        if Some(i) == first_user {
            lines.push(Line::Head("YOUR THEMES"));
        }
        lines.push(Line::Item(i));
    }
    if first_user.is_none() {
        lines.push(Line::Head("YOUR THEMES"));
        lines.push(Line::Empty);
    }
    let visible = ((r.y + r.height - y) / g.row_h).floor().max(0.0) as usize;
    if visible == 0 {
        return;
    }
    let sel_line = lines.iter().position(|l| matches!(l, Line::Item(i) if *i == ui.selected)).unwrap_or(0);
    let top = if sel_line > 0 && matches!(lines[sel_line - 1], Line::Head(_)) { sel_line - 1 } else { sel_line };
    if top < ui.scroll {
        ui.scroll = top;
    } else if sel_line >= ui.scroll + visible {
        ui.scroll = sel_line + 1 - visible;
    }
    ui.scroll = ui.scroll.min(lines.len().saturating_sub(visible));

    let name_x = r.x + pad + g.cw * 2.0;
    let name_cells = 26usize.min(g.cells(r.width * 0.32));
    let tag_x = name_x + g.px(name_cells + 1);
    let sw_x = tag_x + g.px(13);
    let sw_w = (g.cw * 1.6).round();
    let dim = pal.text_primary * 0.85 + pal.pane_bg * 0.15;
    for (vi, line) in lines.iter().skip(ui.scroll).take(visible).enumerate() {
        let ly = y + vi as f32 * g.row_h;
        match *line {
            Line::Head(h) => push_text(text, r.x + pad, g.ty(ly) + 2.0, h.into(), pal.accent, bg),
            Line::Empty => push_text(
                text,
                name_x,
                g.ty(ly),
                "No custom themes yet. Pick a built-in and press E to make your own copy".into(),
                pal.text_faint(),
                bg,
            ),
            Line::Item(i) => {
                let e = &all[i];
                let is_sel = i == ui.selected;
                let row = PaneRect::new(r.x + pad * 0.5, ly, r.width - pad, g.row_h - 1.0);
                let row_bg = if is_sel { pal.pill_active_bg } else { bg };
                if is_sel {
                    rounded_rect(rects, row, row_bg);
                    fill(rects, PaneRect::new(row.x, ly + 3.0, 2.0, (g.row_h - 7.0).max(1.0)), pal.accent);
                }
                zones.push((row, Hit::Theme(i)));
                let active = match &e.source {
                    Source::Builtin(id) => profile.theme_name.is_none() && profile.theme == *id,
                    Source::User(_) => profile.theme_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&e.name)),
                };
                if active {
                    push_text(text, r.x + pad + g.cw * 0.5, g.ty(ly), "\u{2713}".into(), pal.success, row_bg);
                }
                let name_fg = if e.error.is_some() { pal.danger } else if is_sel { pal.text_primary } else { dim };
                push_text(text, name_x, g.ty(ly), ellipsize(&e.name, name_cells), name_fg, row_bg);
                let tag = match (&e.source, &e.error) {
                    (_, Some(_)) => "error".to_string(),
                    (Source::Builtin(_), _) => "built-in".into(),
                    (Source::User(_), _) if !e.warnings.is_empty() => format!("{} note(s)", e.warnings.len()),
                    (Source::User(_), _) => e.def.base.clone().map_or("custom".into(), |b| ellipsize(&format!("< {b}"), 12)),
                };
                let tag_fg = if e.error.is_some() {
                    pal.danger
                } else if !e.warnings.is_empty() {
                    pal.warning
                } else {
                    pal.text_faint()
                };
                push_text(text, tag_x, g.ty(ly), tag, tag_fg, row_bg);
                if e.error.is_some() {
                    continue;
                }
                // Swatches: UI surfaces + accents, then the 16 terminal colors.
                let p = &e.def.palette;
                let ui_cols = [p.window_bg, p.sidebar_bg, p.pane_bg, p.text_primary, p.accent, p.accent_alt, p.success, p.warning, p.danger];
                let sy = g.cy(ly);
                let mut x = sw_x;
                let right = r.x + r.width - pad;
                for c in ui_cols {
                    if x + sw_w > right {
                        break;
                    }
                    swatch(rects, PaneRect::new(x, sy, sw_w, g.cap_h), c, pal.border);
                    x += sw_w + 2.0;
                }
                x += g.cw;
                let ansi = tc::effective_ansi(&e.def);
                let mw = (g.cw * 0.9).round().max(4.0);
                let term_bg = e.def.term.background.unwrap_or(p.pane_bg);
                if x + mw * 16.0 + 4.0 <= right {
                    fill(rects, PaneRect::new(x - 2.0, sy, mw * 16.0 + 4.0, g.cap_h), term_bg);
                    // Two rows of 8: normal colors on top, bright below.
                    let half = (g.cap_h * 0.5).round();
                    for (j, c) in ansi.iter().enumerate() {
                        let col_x = x + mw * (j % 8) as f32 * 2.0;
                        let row_y = if j < 8 { sy + 1.0 } else { sy + half };
                        fill(rects, PaneRect::new(col_x, row_y, mw * 2.0 - 1.0, half - 1.0), *c);
                    }
                }
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_editor(
    ui: &mut ThemeStudioUi,
    r: PaneRect,
    focused: bool,
    g: &Geo,
    pal: &StudioPalette,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
) {
    let ed = ui.editor.as_mut().expect("editor");
    let pad = g.cw.round();
    let bg = pal.pane_bg;
    let dirty = ed.dirty();
    let unsaved_new = ed.path.is_none();

    // Title.
    let mut y = r.y;
    let base = ed.draft.base.clone().unwrap_or_else(|| ed.draft.root.name().to_string());
    let title = format!(" Editing \"{}\"", ed.draft.name);
    let tx = seg(text, g, r.x, g.ty(y), &title, if focused { pal.text_primary } else { pal.text_muted }, bg);
    let mark = if unsaved_new {
        "  new, not saved yet".to_string()
    } else if dirty {
        "  \u{2022} unsaved".to_string()
    } else {
        "  saved".to_string()
    };
    let mx = seg(text, g, tx, g.ty(y), &mark, if dirty || unsaved_new { pal.warning } else { pal.success }, bg);
    let based = format!("   based on {base}");
    seg(text, g, mx, g.ty(y), &ellipsize(&based, g.cells(r.x + r.width - mx)), pal.text_faint(), bg);
    y += g.row_h;

    let items: [(&str, Btn, bool, bool); 7] = [
        ("Save", Btn::Save, dirty || unsaved_new, true),
        ("Revert", Btn::Revert, dirty && !unsaved_new, false),
        ("Undo", Btn::Undo, !ed.undo.is_empty(), false),
        ("Redo", Btn::Redo, !ed.redo.is_empty(), false),
        ("Export...", Btn::Export, ui.pending.is_none(), false),
        ("Copy share code", Btn::CopyShare, true, false),
        ("Close", Btn::Close, true, false),
    ];
    let mut tb = Toolbar { rects, text, zones: &mut ui.zones, g: *g, pal };
    y = tb.row(r.x + pad, r.x + r.width - pad, y, &items);

    let hint = "Up/Down select  \u{00b7}  Enter types a value  \u{00b7}  Space opens the picker  \u{00b7}  Left/Right lightness  \u{00b7}  [ ] hue  \u{00b7}  , . saturation  \u{00b7}  Del auto/reset  \u{00b7}  Ctrl+Z / Ctrl+Y  \u{00b7}  Ctrl+S saves";
    y = match &ui.confirm {
        Some(Confirm::Discard) => banner(
            &mut tb,
            r,
            y,
            "Discard unsaved changes to this theme?",
            pal.warning,
            true,
            &[("Discard", Btn::Yes, true), ("Keep editing", Btn::No, false)],
        ),
        _ if !ui.status.is_empty() => banner(&mut tb, r, y, &ui.status, tone_color(pal, ui.tone), false, &[]),
        _ => banner(&mut tb, r, y, hint, pal.text_faint(), false, &[]),
    };
    let Toolbar { rects, text, zones, .. } = tb;
    fill(rects, PaneRect::new(r.x, y - 1.0, r.width, 1.0), pal.border);

    // Split: key list on the left, preview on the right when there is room.
    let preview_w = if r.width >= g.cw * 100.0 { (g.cw * 40.0).round() } else { 0.0 };
    let list_r = PaneRect::new(r.x, y, r.width - preview_w, r.y + r.height - y);
    if preview_w > 0.0 {
        let pr = PaneRect::new(r.x + r.width - preview_w, y + 4.0, preview_w - pad, r.y + r.height - y - 8.0);
        draw_preview(&ed.draft, pr, g, pal, rects, text);
    }

    enum Line {
        Head(&'static str),
        Item(usize),
    }
    let keys = edit_keys();
    let mut lines = Vec::with_capacity(keys.len() + 12);
    let mut last = "";
    for (i, &k) in keys.iter().enumerate() {
        if KEYS[k].group != last {
            last = KEYS[k].group;
            lines.push(Line::Head(last));
        }
        lines.push(Line::Item(i));
    }
    let visible = ((list_r.height) / g.row_h).floor().max(0.0) as usize;
    if visible == 0 {
        return;
    }
    ed.sel = ed.sel.min(keys.len() - 1);
    let sel_line = lines.iter().position(|l| matches!(l, Line::Item(i) if *i == ed.sel)).unwrap_or(0);
    let top = if sel_line > 0 && matches!(lines[sel_line - 1], Line::Head(_)) { sel_line - 1 } else { sel_line };
    if top < ed.scroll {
        ed.scroll = top;
    } else if sel_line >= ed.scroll + visible {
        ed.scroll = sel_line + 1 - visible;
    }
    ed.scroll = ed.scroll.min(lines.len().saturating_sub(visible));

    let label_x = list_r.x + pad + g.cw * 2.0;
    let val_x = (label_x + g.px(26).min(list_r.width * 0.42)).round();
    let right = list_r.x + list_r.width - pad;
    let dim = pal.text_primary * 0.85 + pal.pane_bg * 0.15;
    let sw_w = g.px(3);
    let mut picker_anchor: Option<(f32, f32)> = None;
    for (vi, line) in lines.iter().skip(ed.scroll).take(visible).enumerate() {
        let ly = y + vi as f32 * g.row_h;
        match *line {
            Line::Head(h) => push_text(text, list_r.x + pad, g.ty(ly) + 2.0, h.to_uppercase(), pal.accent, bg),
            Line::Item(i) => {
                let k = keys[i];
                let kd = &KEYS[k];
                let is_sel = i == ed.sel;
                let row = PaneRect::new(list_r.x + pad * 0.5, ly, list_r.width - pad, g.row_h - 1.0);
                let row_bg = if is_sel { pal.pill_active_bg } else { bg };
                if is_sel {
                    rounded_rect(rects, row, row_bg);
                    fill(rects, PaneRect::new(row.x, ly + 3.0, 2.0, (g.row_h - 7.0).max(1.0)), pal.accent);
                }
                zones.push((row, Hit::Row(k)));
                let cur = (kd.get)(&ed.draft);
                let changed = cur != (kd.get)(&ed.saved);
                if changed {
                    push_text(text, list_r.x + pad + g.cw * 0.5, g.ty(ly), "\u{2022}".into(), pal.warning, row_bg);
                }
                push_text(text, label_x, g.ty(ly), ellipsize(kd.label, g.cells(val_x - label_x - g.cw)), if is_sel { pal.text_primary } else { dim }, row_bg);
                let sy = g.cy(ly);

                // Inline input replaces the value column.
                if let Some((_, buf)) = ed.input.as_ref().filter(|(ik, _)| *ik == k) {
                    let w = (right - val_x).max(g.cw * 8.0);
                    let box_r = PaneRect::new(val_x, sy, w, g.cap_h);
                    rounded_outline(rects, box_r, pal.accent, pal.pill_bg);
                    let hint = match kd.kind {
                        Kind::Color => "  #rrggbb, Enter sets",
                        Kind::OptColor => "  #rrggbb or empty for auto",
                        _ => "  Enter sets, Esc cancels",
                    };
                    let shown = format!("{buf}_");
                    let x2 = seg(text, g, val_x + g.cw, g.ty(ly), &ellipsize(&shown, g.cells(w - 2.0 * g.cw)), pal.text_primary, pal.pill_bg);
                    if x2 + g.px(hint.len()) < val_x + w {
                        seg(text, g, x2, g.ty(ly), hint, pal.text_faint(), pal.pill_bg);
                    }
                    zones.push((box_r, Hit::Value(k)));
                    continue;
                }

                match kd.kind {
                    Kind::Color | Kind::OptColor => {
                        let eff = tc::effective_color(&ed.draft, kd).unwrap_or(pal.pane_bg);
                        let sw = PaneRect::new(val_x, sy, sw_w, g.cap_h);
                        swatch(rects, sw, eff, if is_sel { pal.accent } else { pal.border });
                        zones.push((sw, Hit::Swatch(k)));
                        if ed.picker.as_ref().is_some_and(|p| p.key == k) {
                            picker_anchor = Some((val_x, ly));
                        }
                        let vx = val_x + sw_w + g.cw;
                        let (s, fg) = match &cur {
                            Val::Opt(None) => (format!("auto ({})", tc::hex(eff)), pal.text_faint()),
                            v => (val_text(kd, v), if is_sel { pal.text_primary } else { dim }),
                        };
                        let end = seg(text, g, vx, g.ty(ly), &s, fg, row_bg);
                        zones.push((PaneRect::new(vx, sy, end - vx + g.cw, g.cap_h), Hit::Value(k)));
                        if kd.kind == Kind::OptColor && !matches!(cur, Val::Opt(None)) && end + g.cap_w("auto") + g.cw < right {
                            let tbx = end + g.cw;
                            let label = "auto";
                            let b = PaneRect::new(tbx, sy, g.cap_w(label), g.cap_h);
                            rounded_outline(rects, b, pal.border, pal.pill_bg);
                            push_text(text, b.x + g.cw, g.ty(ly), label.into(), pal.text_muted, pal.pill_bg);
                            zones.push((b, Hit::Auto(k)));
                        }
                    },
                    Kind::Num { .. } => {
                        let n = if let Val::Num(n) = cur { n } else { 0.0 };
                        let track_w = g.px(18).min((right - val_x - g.px(8)).max(g.cw * 4.0));
                        let track = PaneRect::new(val_x, sy, track_w, g.cap_h);
                        let th = 4.0f32.min(g.cap_h);
                        let bar = PaneRect::new(track.x, (track.y + (g.cap_h - th) * 0.5).round(), track.width, th);
                        rounded_rect(rects, bar, mix(pal.border, row_bg, 0.2));
                        let frac = slider_frac(kd.kind, n);
                        fill(rects, PaneRect::new(bar.x, bar.y, (bar.width * frac).round(), bar.height), pal.accent);
                        let kw = (g.cw * 0.8).round().max(6.0);
                        let kx = (bar.x + bar.width * frac - kw * 0.5).round().clamp(bar.x, bar.x + bar.width - kw);
                        rounded_outline(rects, PaneRect::new(kx, track.y, kw, g.cap_h), pal.accent, pal.text_primary);
                        zones.push((track, Hit::Slider(k)));
                        let vx = track.x + track.width + g.cw;
                        let s = val_text(kd, &cur);
                        let end = seg(text, g, vx, g.ty(ly), &s, if is_sel { pal.text_primary } else { dim }, row_bg);
                        zones.push((PaneRect::new(vx, sy, end - vx + g.cw, g.cap_h), Hit::Value(k)));
                    },
                    Kind::Bool => {
                        let on = matches!(cur, Val::Bool(true));
                        let label = if on { "On" } else { "Off" };
                        let w = g.px(5);
                        let b = PaneRect::new(val_x, sy, w, g.cap_h);
                        let (border, fillc) = if on { (pal.accent, mix(row_bg, pal.accent, 0.35)) } else { (pal.border, pal.pill_bg) };
                        rounded_outline(rects, b, border, fillc);
                        push_text(text, b.x + g.cw, g.ty(ly), label.into(), pal.text_primary, fillc);
                        zones.push((b, Hit::Toggle(k)));
                    },
                    Kind::Text => {
                        let s = val_text(kd, &cur);
                        let (s, fg) = if s.is_empty() { ("(empty)".to_string(), pal.text_faint()) } else { (s, if is_sel { pal.text_primary } else { dim }) };
                        let s = ellipsize(&s, g.cells(right - val_x));
                        let end = seg(text, g, val_x, g.ty(ly), &s, fg, row_bg);
                        zones.push((PaneRect::new(val_x, sy, (end - val_x).max(g.cw * 8.0), g.cap_h), Hit::Value(k)));
                    },
                }
            },
        }
    }

    // HSV picker popover (drawn last, on top of the list).
    if ed.picker.is_none() {
        return;
    }
    let Some((ax, ay)) = picker_anchor else {
        // The edited color scrolled out of view: close the picker.
        ed.picker = None;
        return;
    };
    let ppad = 8.0f32;
    let sq = (g.ch * 9.0).round().max(96.0);
    let hue_w = (g.cw * 2.0).round().max(12.0);
    let info_h = g.row_h * 2.0;
    let pw = ppad * 3.0 + sq + hue_w;
    let ph = ppad * 3.0 + sq + info_h;
    let px = ax.min(r.x + r.width - pw - 4.0).max(r.x + 4.0).round();
    let below = ay + g.row_h + 2.0;
    let py = if below + ph <= r.y + r.height { below } else { (ay - ph - 2.0).max(r.y + 2.0) }.round();
    let panel = PaneRect::new(px, py, pw, ph);
    let p = ed.picker.as_mut().expect("picker");
    occlude(text, panel, g.cw, g.ch);
    // Drop shadow + panel.
    crate::workspace::chrome::fill_a(rects, PaneRect::new(px + 3.0, py + 4.0, pw, ph), Rgb::new(0, 0, 0), 0.35);
    rounded_outline(rects, panel, pal.border_focus, pal.sidebar_bg);
    let sv = PaneRect::new(px + ppad, py + ppad, sq, sq);
    let hue = PaneRect::new(sv.x + sq + ppad, sv.y, hue_w, sq);
    p.panel = panel;
    p.sv = sv;
    p.hue = hue;
    // SV square as a 16x16 grid of cells.
    const N: usize = 16;
    let cell = sq / N as f32;
    for j in 0..N {
        for i in 0..N {
            let s = (i as f32 + 0.5) / N as f32;
            let v = 1.0 - (j as f32 + 0.5) / N as f32;
            let x0 = (sv.x + i as f32 * cell).round();
            let y0 = (sv.y + j as f32 * cell).round();
            let x1 = (sv.x + (i + 1) as f32 * cell).round();
            let y1 = (sv.y + (j + 1) as f32 * cell).round();
            fill(rects, PaneRect::new(x0, y0, x1 - x0, y1 - y0), tc::from_hsv(p.h, s, v));
        }
    }
    // Hue bar.
    const HN: usize = 36;
    let hc = sq / HN as f32;
    for j in 0..HN {
        let y0 = (hue.y + j as f32 * hc).round();
        let y1 = (hue.y + (j + 1) as f32 * hc).round();
        fill(rects, PaneRect::new(hue.x, y0, hue.width, y1 - y0), tc::from_hsv((j as f32 + 0.5) * 360.0 / HN as f32, 1.0, 1.0));
    }
    // Markers.
    let mx = (sv.x + p.s * sv.width).round();
    let my = (sv.y + (1.0 - p.v) * sv.height).round();
    let ring = if p.v > 0.55 { Rgb::new(0, 0, 0) } else { Rgb::new(255, 255, 255) };
    crate::workspace::chrome::rounded_frame(rects, PaneRect::new(mx - 4.0, my - 4.0, 9.0, 9.0), ring);
    let hy = (hue.y + p.h / 360.0 * hue.height).round();
    fill(rects, PaneRect::new(hue.x - 2.0, hy - 1.0, hue.width + 4.0, 3.0), Rgb::new(255, 255, 255));
    fill(rects, PaneRect::new(hue.x - 2.0, hy, hue.width + 4.0, 1.0), Rgb::new(0, 0, 0));
    // Old / new swatches + values.
    let iy = sv.y + sq + ppad;
    let cur = p.color();
    let half = ((pw - ppad * 2.0) * 0.5).floor();
    let sw_h = (g.row_h - 4.0).round();
    fill(rects, PaneRect::new(px + ppad, iy, half, sw_h), p.orig);
    fill(rects, PaneRect::new(px + ppad + half, iy, half, sw_h), cur);
    let lbl_fg = |c: Rgb| if tc::luminance(c) > 0.55 { Rgb::new(0, 0, 0) } else { Rgb::new(255, 255, 255) };
    push_text(text, px + ppad + 4.0, iy + ((sw_h - g.ch) * 0.5).round(), "before".into(), lbl_fg(p.orig), p.orig);
    push_text(text, px + ppad + half + 4.0, iy + ((sw_h - g.ch) * 0.5).round(), tc::hex(cur), lbl_fg(cur), cur);
    let vy = iy + g.row_h;
    let vals = format!("H {:>3.0}  S {:>3.0}%  V {:>3.0}%", p.h, p.s * 100.0, p.v * 100.0);
    push_text(text, px + ppad, g.ty(vy), ellipsize(&vals, g.cells(pw - ppad * 2.0)), pal.text_muted, pal.sidebar_bg);
    zones.push((panel, Hit::PickPanel));
    zones.push((sv, Hit::PickSv));
    zones.push((hue, Hit::PickHue));
}

/// Terminal + chrome sample in the theme's colors.
fn draw_preview(
    d: &ThemeDef,
    r: PaneRect,
    g: &Geo,
    pal: &StudioPalette,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
) {
    let p = &d.palette;
    push_text(text, r.x + g.cw, g.ty(r.y - 4.0), "PREVIEW".into(), pal.accent, pal.pane_bg);
    let mut y = r.y + g.row_h - 4.0;
    // Mini chrome: top bar, sidebar, pane with accent pill.
    let chrome_h = g.row_h * 4.0;
    if y + chrome_h > r.y + r.height {
        return;
    }
    let frame = PaneRect::new(r.x, y, r.width, chrome_h);
    rounded_outline(rects, frame, p.border, p.window_bg);
    fill(rects, PaneRect::new(r.x + 1.0, y + 1.0, r.width - 2.0, g.row_h - 2.0), p.topbar_bg);
    push_text(text, r.x + g.cw, g.ty(y), "jcode+".into(), p.text_primary, p.topbar_bg);
    let side_w = g.px(10);
    fill(rects, PaneRect::new(r.x + 1.0, y + g.row_h, side_w, chrome_h - g.row_h - 1.0), p.sidebar_bg);
    push_text(text, r.x + g.cw, g.ty(y + g.row_h), "Threads".into(), p.text_muted, p.sidebar_bg);
    let sel_r = PaneRect::new(r.x + 3.0, g.cy(y + g.row_h * 2.0), side_w - 4.0, g.cap_h);
    rounded_rect(rects, sel_r, p.pill_active_bg);
    push_text(text, r.x + g.cw, g.ty(y + g.row_h * 2.0), "main".into(), p.text_primary, p.pill_active_bg);
    let pane = PaneRect::new(r.x + side_w + 4.0, y + g.row_h + 3.0, r.width - side_w - 8.0, chrome_h - g.row_h - 7.0);
    rounded_outline(rects, pane, p.border_focus, p.pane_bg);
    let px = pane.x + g.cw;
    let x = seg(text, g, px, g.ty(pane.y), "Ready", p.success, p.pane_bg);
    seg(text, g, x + g.cw, g.ty(pane.y), "2 warnings", p.warning, p.pane_bg);
    let btn = "Send";
    let bw = g.cap_w(btn);
    let b = PaneRect::new(pane.x + pane.width - bw - 6.0, g.cy(pane.y + g.row_h), bw, g.cap_h);
    rounded_rect(rects, b, p.accent);
    push_text(text, b.x + g.cw, g.ty(pane.y + g.row_h), btn.into(), p.style.primary_text, p.accent);
    seg(text, g, px, g.ty(pane.y + g.row_h), "muted text", p.text_muted, p.pane_bg);
    y += chrome_h + 6.0;

    // Terminal sample.
    let fg = d.term.foreground.unwrap_or(p.text_primary);
    let tbg = d.term.background.unwrap_or(p.pane_bg);
    let ansi = tc::effective_ansi(d);
    let auto = |key: &str| tc::auto_term_color(d, key);
    let sel_bg = d.term.selection.unwrap_or_else(|| auto("selection"));
    let sel_fg = d.term.selection_text.unwrap_or_else(|| auto("selection_text"));
    let cur_bg = d.term.cursor.unwrap_or_else(|| auto("cursor"));
    let cur_fg = d.term.cursor_text.unwrap_or_else(|| auto("cursor_text"));
    let lines = 8.0;
    let term_h = (g.ch * lines + 12.0).min(r.y + r.height - y);
    if term_h < g.ch * 3.0 {
        return;
    }
    let term = PaneRect::new(r.x, y, r.width, term_h);
    rounded_outline(rects, term, p.border, tbg);
    let lx = term.x + g.cw;
    let mut ty = term.y + 6.0;
    let max_y = term.y + term.height - g.ch;
    let mut line = |parts: &[(&str, Rgb, Rgb)], text: &mut Vec<OverlayTextLine>| {
        if ty > max_y {
            return;
        }
        let mut x = lx;
        for (s, f, b) in parts {
            if *b != tbg {
                fill(rects, PaneRect::new(x, ty, g.px(s.chars().count()), g.ch), *b);
            }
            x = seg(text, g, x, ty, s, *f, *b);
        }
        ty += g.ch;
    };
    line(&[("~/src/app", ansi[4], tbg), (" on ", fg, tbg), ("main", ansi[5], tbg)], text);
    line(&[("$ ", ansi[2], tbg), ("cargo test", fg, tbg)], text);
    line(&[("   Compiling", ansi[10], tbg), (" app v0.1.0", fg, tbg)], text);
    line(&[("warning", ansi[3], tbg), (": unused variable", fg, tbg)], text);
    line(&[("error", ansi[1], tbg), ("[E0308]: ", fg, tbg), ("mismatched", ansi[9], tbg)], text);
    line(&[("test ", fg, tbg), ("parse", ansi[6], tbg), (" ... ", fg, tbg), ("ok", ansi[2], tbg)], text);
    line(&[("$ ", ansi[2], tbg), ("selected", sel_fg, sel_bg), (" text ", fg, tbg), (" ", cur_fg, cur_bg)], text);
    // 16-color strip.
    if ty + g.ch <= term.y + term.height {
        let cw2 = ((term.width - 2.0 * g.cw) / 16.0).floor().max(2.0);
        for (i, c) in ansi.iter().enumerate() {
            fill(rects, PaneRect::new(lx + i as f32 * cw2, ty + 2.0, cw2 - 1.0, (g.ch - 4.0).max(2.0)), *c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(section: &str, k: &str) -> usize {
        tc::find_key(section, k).unwrap()
    }

    #[test]
    fn edits_coalesce_undo_redo_and_revert() {
        let def = ThemeDef::builtin(StudioThemeId::default());
        let restore = Restore { theme: def.root, name: None, custom: ActiveTheme::default() };
        let mut tied = def.clone();
        tied.palette.border_focus = tied.palette.accent;
        let mut ed = Editor::new(tied, None, restore);
        let accent = key("ui", "accent");
        let t0 = Instant::now();
        assert!(ed.apply(accent, Val::Color(Rgb::new(10, 20, 30)), t0));
        assert!(ed.apply(accent, Val::Color(Rgb::new(11, 20, 30)), t0 + Duration::from_millis(100)));
        // Same key within the window: one undo step.
        assert_eq!(ed.undo.len(), 1);
        // Tied focus border follows the accent.
        assert_eq!(ed.draft.palette.border_focus, Rgb::new(11, 20, 30));
        // No-op edits do not add steps.
        assert!(!ed.apply(accent, Val::Color(Rgb::new(11, 20, 30)), t0 + Duration::from_secs(5)));
        let radius = key("ui", "radius");
        assert!(ed.apply(radius, Val::Num(3.0), t0 + Duration::from_secs(5)));
        assert_eq!(ed.undo.len(), 2);
        assert!(ed.dirty());
        let rev = ed.draft.rev;
        assert!(ed.undo());
        assert_ne!(ed.draft.rev, rev, "undo must bump the revision so windows re-apply");
        assert_eq!(ed.draft.palette.style.radius, def.palette.style.radius);
        assert!(ed.redo());
        assert_eq!(ed.draft.palette.style.radius, 3);
        // A new edit clears redo.
        ed.undo();
        let other = if def.palette.style.radius == 2 { 1.0 } else { 2.0 };
        assert!(ed.apply(radius, Val::Num(other), t0 + Duration::from_secs(9)));
        assert!(ed.redo.is_empty());
        assert!(ed.revert());
        assert!(!ed.dirty());
        assert!(ed.undo(), "revert itself is undoable");
        assert!(ed.dirty());
    }

    #[test]
    fn pane_bg_edit_rederives_light_mode() {
        let def = ThemeDef::builtin(StudioThemeId::default());
        let restore = Restore { theme: def.root, name: None, custom: ActiveTheme::default() };
        let mut ed = Editor::new(def, None, restore);
        ed.apply(key("ui", "pane_bg"), Val::Color(Rgb::new(250, 250, 250)), Instant::now());
        assert!(ed.draft.palette.is_light);
        ed.apply(key("ui", "pane_bg"), Val::Color(Rgb::new(10, 10, 10)), Instant::now());
        assert!(!ed.draft.palette.is_light);
    }

    #[test]
    fn inline_input_parses_every_kind() {
        let k = |s, n| &KEYS[key(s, n)];
        assert_eq!(parse_input(k("ui", "accent"), " #ff0080 ").unwrap(), Val::Color(Rgb::new(255, 0, 128)));
        assert!(parse_input(k("ui", "accent"), "pink").is_err());
        assert_eq!(parse_input(k("terminal", "color1"), "auto").unwrap(), Val::Opt(None));
        assert_eq!(parse_input(k("terminal", "color1"), "").unwrap(), Val::Opt(None));
        assert_eq!(parse_input(k("terminal", "color1"), "#123").unwrap(), Val::Opt(Some(Rgb::new(0x11, 0x22, 0x33))));
        assert_eq!(parse_input(k("ui", "radius"), "2.6").unwrap(), Val::Num(3.0));
        assert!(parse_input(k("ui", "radius"), "9").is_err());
        assert!(parse_input(k("ui", "gloss_alpha"), "x").is_err());
        assert_eq!(parse_input(k("ui", "glossy"), "ON").unwrap(), Val::Bool(true));
        assert_eq!(parse_input(k("meta", "name"), "  Neon  ").unwrap(), Val::Text("Neon".into()));
    }

    #[test]
    fn sliders_snap_and_clamp() {
        let alpha = KEYS[key("ui", "gloss_alpha")].kind;
        assert_eq!(slider_value(alpha, 0.0), 0.0);
        assert_eq!(slider_value(alpha, 1.5), 1.0);
        assert!((slider_value(alpha, 0.335) - 0.34).abs() < 1e-6);
        assert!((slider_frac(alpha, 0.5) - 0.5).abs() < 1e-6);
        let radius = KEYS[key("ui", "radius")].kind;
        assert_eq!(slider_value(radius, 0.6), 2.0);
        assert_eq!(nudge_num(radius, 4.0, 1.0, false), 4.0);
        assert_eq!(nudge_num(radius, 0.0, 1.0, true), 4.0);
        let opacity = KEYS[key("window", "opacity")].kind;
        assert!((nudge_num(opacity, 0.9, -1.0, false) - 0.89).abs() < 1e-6);
    }

    #[test]
    fn picker_maps_pointer_to_hsv() {
        let mut p = Picker::new(0, Rgb::new(255, 0, 0));
        assert!((p.h - 0.0).abs() < 1e-3 && (p.s - 1.0).abs() < 1e-3 && (p.v - 1.0).abs() < 1e-3);
        p.sv = PaneRect::new(100.0, 100.0, 100.0, 100.0);
        p.hue = PaneRect::new(210.0, 100.0, 10.0, 100.0);
        p.set_from(Drag::Sv, 150.0, 125.0);
        assert!((p.s - 0.5).abs() < 1e-3 && (p.v - 0.75).abs() < 1e-3);
        p.set_from(Drag::Hue, 215.0, 150.0);
        assert!((p.h - 180.0).abs() < 0.1);
        // Out-of-bounds drags clamp.
        p.set_from(Drag::Sv, 0.0, 500.0);
        assert_eq!((p.s, p.v), (0.0, 0.0));
        // Hue is kept in picker state even at zero saturation.
        assert!((p.h - 180.0).abs() < 0.1);
    }

    #[test]
    fn nudges_start_auto_colors_from_their_resolved_value() {
        let def = ThemeDef::builtin(StudioThemeId::default());
        let kd = &KEYS[key("terminal", "color9")];
        let mut d = def.clone();
        d.term.ansi[9] = None;
        let auto = tc::effective_color(&d, kd).unwrap();
        let v = nudge_color(&d, kd, |c| tc::nudge_lightness(c, 0.1)).unwrap();
        match v {
            Val::Opt(Some(c)) => assert_ne!(c, auto),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn theme_paths_and_occlusion() {
        assert!(is_theme_path(Path::new("C:/x/Neon.JCODE-THEME.toml")));
        assert!(!is_theme_path(Path::new("C:/x/alacritty.toml")));
        let mut text = vec![
            OverlayTextLine { x: 0.0, y: 0.0, text: "far away".into(), fg: Rgb::new(0, 0, 0), bg: Rgb::new(0, 0, 0) },
            OverlayTextLine { x: 90.0, y: 50.0, text: "under".into(), fg: Rgb::new(0, 0, 0), bg: Rgb::new(0, 0, 0) },
        ];
        occlude(&mut text, PaneRect::new(100.0, 40.0, 50.0, 50.0), 8.0, 16.0);
        assert_eq!(text.len(), 1);
        assert_eq!(text[0].text, "far away");
    }
}
