//! Top-bar model picker: a `provider · model` pill that opens a grouped, searchable dropdown of
//! every model offered by the providers the user is logged in to.

use std::time::Duration;

use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, ModifiersState};

use alacritty_terminal::event_loop::Msg;

use crate::display::{OverlayRect, OverlayTextLine, SizeInfo, WorkspaceRenderOverlay};
use crate::event::EventProxy;
use crate::workspace::{PaneKind, SpawnOptions, Workspace};
use crate::workspace::chrome;
use crate::workspace::dropdown::{Dropdown, DropdownEvent, DropdownItem};
use crate::workspace::effort_picker::{self, EffortPicker};
use crate::workspace::icons::{self, Icon};
use crate::workspace::layout::PaneRect;
use crate::workspace::models::{self, ModelCatalog, STALE_AFTER, SharedCatalog};
use crate::workspace::theme::{StudioPalette, StudioProfile};

/// Value separator between provider id and model in dropdown values.
const SEP: char = '\u{1f}';

/// A user choice from the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    pub provider: String,
    pub model: String,
}

/// Gap between the effort pill and the model pill.
const PILL_GAP: f32 = 6.0;

pub struct ModelPicker {
    pub catalog: SharedCatalog,
    pub dropdown: Dropdown,
    /// Reasoning effort pill + dropdown, drawn directly left of the model pill.
    pub effort: EffortPicker,
    /// Pill rect from the last frame.
    pub pill: Option<PaneRect>,
    seen_generation: u64,
    cursor: (f32, f32),
    /// Cached pill label keyed by (provider, model, catalog generation).
    label_cache: Option<(Option<String>, Option<String>, u64, String)>,
    /// Letter of a picker shortcut whose key release must not reach the terminal.
    pub shortcut_down: Option<&'static str>,
}

impl Default for ModelPicker {
    fn default() -> Self {
        let catalog = models::global();
        // Refresh once per process launch so the cached list never goes too far out of date.
        if models::lock(&catalog).last_attempt.is_none() {
            models::spawn_refresh(&catalog, None);
        }
        let mut dropdown = Dropdown::new("Search models...");
        dropdown.empty_hint = "Loading models...".into();
        Self {
            catalog,
            dropdown,
            effort: EffortPicker::default(),
            pill: None,
            seen_generation: 0,
            cursor: (0.0, 0.0),
            label_cache: None,
            shortcut_down: None,
        }
    }
}

/// Text shown in the pill.
pub fn pill_label(provider: Option<&str>, model: Option<&str>, cat: &ModelCatalog) -> String {
    let provider_label = |id: &str| {
        cat.provider(id).map(|p| short_provider(&p.label)).unwrap_or_else(|| friendly_provider(id))
    };
    let with = |p: String, m: &str| format!("{p} \u{b7} {}", short_model(&p, m));
    match (provider, model) {
        (Some(p), Some(m)) => with(provider_label(p), m),
        (None, Some(m)) => match cat.provider_for_model(m, None) {
            Some(p) => with(provider_label(p), m),
            None => m.to_string(),
        },
        (Some(p), None) => format!("{} \u{b7} default", provider_label(p)),
        (None, None) => "Model \u{b7} default".to_string(),
    }
}

/// Friendly name for a provider id when the catalog does not know it yet.
pub fn friendly_provider(id: &str) -> String {
    let base = id.strip_suffix("-oauth").or_else(|| id.strip_suffix("-api")).unwrap_or(id);
    match base {
        "claude" | "anthropic" => "Claude".into(),
        "openai" | "codex" => "OpenAI".into(),
        "openrouter" => "OpenRouter".into(),
        "opencode-go" => "OpenCode Go".into(),
        "opencode" => "OpenCode".into(),
        "antigravity" => "Antigravity".into(),
        "gemini" | "google" => "Gemini".into(),
        "copilot" | "github-copilot" => "Copilot".into(),
        "cursor" => "Cursor".into(),
        "xai" | "grok" => "xAI".into(),
        other => other
            .split(['-', '_'])
            .filter(|w| !w.is_empty())
            .map(|w| {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Drop a model prefix that repeats the provider name (`Claude` + `claude-opus-5` -> `opus-5`).
fn short_model<'a>(provider_label: &str, model: &'a str) -> &'a str {
    let n = provider_label.len();
    match model.get(..n) {
        Some(head) if n > 0 && head.eq_ignore_ascii_case(provider_label) => {
            model[n..].strip_prefix(['-', '/', ':']).filter(|r| !r.is_empty()).unwrap_or(model)
        },
        _ => model,
    }
}

/// `Anthropic/Claude` -> `Claude`, `Google (Antigravity)` -> `Antigravity`.
fn short_provider(label: &str) -> String {
    let l = label.rsplit('/').next().unwrap_or(label).trim();
    if let (Some(a), Some(b)) = (l.find('('), l.rfind(')')) {
        if a < b {
            return l[a + 1..b].trim().to_string();
        }
    }
    l.to_string()
}

/// Dropdown items grouped by provider.
pub fn build_items(cat: &ModelCatalog, provider: Option<&str>, model: Option<&str>) -> Vec<DropdownItem> {
    let active_provider = match (provider, model) {
        (Some(p), _) => Some(p.to_string()),
        (None, Some(m)) => cat.provider_for_model(m, None).map(str::to_string),
        _ => None,
    };
    let mut items = Vec::new();
    for p in &cat.providers {
        items.push(DropdownItem::Header(p.label.clone()));
        for m in &p.models {
            let selected = model == Some(m.as_str()) && active_provider.as_deref() == Some(&p.id);
            let detail = (p.selected_model.as_deref() == Some(m.as_str())).then(|| "default".into());
            items.push(DropdownItem::Option {
                label: m.clone(),
                value: format!("{}{SEP}{m}", p.id),
                detail,
                selected,
            });
        }
    }
    items
}

pub fn parse_value(value: &str) -> Option<ModelChoice> {
    let (provider, model) = value.split_once(SEP)?;
    Some(ModelChoice { provider: provider.into(), model: model.into() })
}

/// Bytes typed into a running jcode TUI to switch its model.
pub fn model_command(model: &str) -> Vec<u8> {
    format!("/model {model}\r").into_bytes()
}

/// Cells taken by the model icon plus its gap (0 when icons are off).
fn icon_slot() -> usize {
    let icon = Icon::Model.prefix();
    if icon.is_empty() { 0 } else { icons::cells(icon) + 1 }
}

impl ModelPicker {
    pub fn is_open(&self) -> bool {
        self.dropdown.open || self.effort.is_open()
    }

    /// Restore the persisted choice into spawn defaults.
    pub fn restore_from_profile(profile: &StudioProfile) -> (Option<String>, Option<String>) {
        let clean = |s: &Option<String>| s.clone().filter(|v| !v.is_empty());
        (clean(&profile.last_provider), clean(&profile.last_model))
    }

    fn empty_hint(cat: &ModelCatalog) -> String {
        if cat.loading {
            "Loading models...".into()
        } else if let Some(e) = &cat.last_error {
            e.clone()
        } else {
            "No matching models".into()
        }
    }

    /// Toggle the dropdown open/closed. Opening refreshes a stale catalog in the background.
    pub fn toggle(&mut self, provider: Option<&str>, model: Option<&str>, wake: Option<EventProxy>) {
        if self.dropdown.open {
            self.dropdown.close();
            return;
        }
        self.effort.dropdown.close();
        // Retry quickly after failures, otherwise refresh every few minutes.
        let max_age = if models::lock(&self.catalog).last_error.is_some() {
            Duration::from_secs(15)
        } else {
            STALE_AFTER
        };
        models::refresh_if_stale(&self.catalog, max_age, wake);
        let cat = models::lock(&self.catalog);
        let items = build_items(&cat, provider, model);
        self.seen_generation = cat.generation;
        self.dropdown.empty_hint = Self::empty_hint(&cat);
        drop(cat);
        self.dropdown.open_with(items);
    }

    /// Pill label, rebuilt only when the inputs or the catalog change.
    fn cached_label(&mut self, provider: Option<&str>, model: Option<&str>) -> (&str, bool) {
        let cat = models::lock(&self.catalog);
        let (generation, loading) = (cat.generation, cat.loading);
        let fresh = matches!(&self.label_cache, Some((p, m, g, _))
            if p.as_deref() == provider && m.as_deref() == model && *g == generation);
        if !fresh {
            let label = pill_label(provider, model, &cat);
            self.label_cache =
                Some((provider.map(str::to_string), model.map(str::to_string), generation, label));
        }
        drop(cat);
        (self.label_cache.as_ref().map_or("", |(.., l)| l.as_str()), loading)
    }

    /// Width to reserve in the top bar for the effort + model pills.
    pub fn desired_width(&mut self, provider: Option<&str>, model: Option<&str>, cw: f32) -> f32 {
        let chars = self.cached_label(provider, model).0.chars().count().min(40) + 2 + icon_slot();
        (chars as f32 * cw.max(1.0) + 16.0).round() + PILL_GAP + EffortPicker::desired_width(cw)
    }

    /// Draw the pill into `slot` (top bar). Call [`Self::build_popup`] last in the frame.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        slot: PaneRect,
        text_y: f32,
        provider: Option<&str>,
        model: Option<&str>,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        {
            let cat = models::lock(&self.catalog);
            if self.dropdown.open && cat.generation != self.seen_generation {
                self.dropdown.set_items(build_items(&cat, provider, model));
                self.dropdown.empty_hint = Self::empty_hint(&cat);
            }
            self.seen_generation = cat.generation;
        }
        let (label, loading) = self.cached_label(provider, model);

        let cw1 = cw.max(1.0);
        let pad = 8.0;
        // The fixed-width effort pill takes the left part of the slot.
        let model_room = slot.width - EffortPicker::desired_width(cw) - PILL_GAP;
        let slot_cells = icon_slot();
        let max_chars = (((model_room - pad * 2.0) / cw1).floor() as usize).saturating_sub(2 + slot_cells);
        if max_chars < 4 {
            self.pill = None;
            self.effort.pill = None;
            return;
        }
        let mut shown: String = label.chars().take(max_chars).collect();
        if label.chars().count() > max_chars {
            shown.pop();
            shown.push('~');
        }
        let arrow = icons::dropdown_arrow(self.dropdown.open);
        let w = ((shown.chars().count() + 2 + slot_cells) as f32 * cw1 + pad * 2.0).round().min(model_room);
        let pill = PaneRect::new((slot.x + slot.width - w).round(), slot.y, w, slot.height);
        let hovered = pill.contains(self.cursor.0, self.cursor.1);
        let bg = if self.dropdown.open || hovered { pal.pill_active_bg } else { pal.pill_bg };
        let border = if self.dropdown.open { pal.border_focus } else { pal.border };
        chrome::rounded_outline(rects, pill, border, bg);
        if slot_cells > 0 {
            text.push(OverlayTextLine {
                x: (pill.x + pad).round(),
                y: text_y,
                text: Icon::Model.prefix().into(),
                fg: pal.accent,
                bg,
            });
        }
        text.push(OverlayTextLine {
            x: (pill.x + pad + slot_cells as f32 * cw1).round(),
            y: text_y,
            text: shown,
            fg: pal.text_primary,
            bg,
        });
        text.push(OverlayTextLine {
            x: (pill.x + pill.width - pad - cw1).round(),
            y: text_y,
            text: if loading && !self.dropdown.open { "~".into() } else { arrow.into() },
            fg: pal.text_muted,
            bg,
        });
        self.pill = Some(pill);

        // Effort pill directly left of the model pill.
        let current = effort_picker::current_effort(self.effort.picked, provider);
        self.effort.build(pill.x - PILL_GAP, slot, text_y, current, cw, ch, pal, rects, text);
    }

    /// Draw the open dropdown on top of everything already in `rects`/`text`.
    ///
    /// The renderer paints all rects before all text, so text lines from other chrome that fall
    /// under the popup are removed to keep it opaque.
    #[allow(clippy::too_many_arguments)]
    pub fn build_popup(
        &mut self,
        win_w: f32,
        win_h: f32,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        if self.pill.is_none() {
            self.dropdown.close();
        }
        if self.effort.pill.is_none() {
            self.effort.dropdown.close();
        }
        // Only one popup is ever open; pick whichever it is.
        let (dropdown, anchor) = if self.dropdown.open {
            (&mut self.dropdown, self.pill)
        } else if self.effort.dropdown.open {
            (&mut self.effort.dropdown, self.effort.pill)
        } else {
            return;
        };
        let Some(anchor) = anchor else { return };
        let mut popup_text = Vec::new();
        dropdown.build(anchor, win_w, win_h, cw, ch, pal, rects, &mut popup_text);
        let b = dropdown.bounds;
        text.retain(|t| {
            let w = t.text.chars().count() as f32 * cw;
            t.y + ch <= b.y - 1.0 || t.y >= b.y + b.height + 3.0 || t.x + w <= b.x - 1.0 || t.x >= b.x + b.width + 2.0
        });
        text.extend(popup_text);
    }

    /// Left press on the effort pill/dropdown. `(consumed, picked level)`.
    pub fn handle_effort_click(&mut self, px: f32, py: f32, provider: Option<&str>) -> (bool, Option<String>) {
        if self.effort.pill.is_some_and(|p| p.contains(px, py)) && !self.effort.is_open() {
            self.dropdown.close();
        }
        // Model pill while the effort list is open: switch menus instead of only dismissing.
        if self.effort.is_open() && self.pill.is_some_and(|p| p.contains(px, py)) {
            self.effort.dropdown.close();
            return (false, None);
        }
        let current = effort_picker::current_effort(self.effort.picked, provider);
        self.effort.handle_click(px, py, provider, current)
    }

    /// Open/close the effort dropdown (closes the model dropdown).
    pub fn toggle_effort(&mut self, provider: Option<&str>) {
        self.dropdown.close();
        let current = effort_picker::current_effort(self.effort.picked, provider);
        self.effort.toggle(provider, current);
    }

    /// Left press. `Some(choice)` when a model was picked. `consumed` tells whether to stop.
    pub fn handle_click(
        &mut self,
        px: f32,
        py: f32,
        provider: Option<&str>,
        model: Option<&str>,
        wake: Option<EventProxy>,
    ) -> (bool, Option<ModelChoice>) {
        if self.pill.is_some_and(|p| p.contains(px, py)) {
            self.toggle(provider, model, wake);
            return (true, None);
        }
        match self.dropdown.handle_click(px, py) {
            DropdownEvent::Ignored => (false, None),
            DropdownEvent::Selected(v) => (true, parse_value(&v)),
            // Click outside closes the menu and is swallowed so it does not hit what is below.
            DropdownEvent::Changed | DropdownEvent::Closed => (true, None),
        }
    }

    /// Keyboard while open. Returns `None` when not consumed.
    pub fn handle_key(
        &mut self,
        key: &Key,
        ctrl_or_alt: bool,
    ) -> Option<Option<ModelChoice>> {
        match self.dropdown.handle_key(key, ctrl_or_alt) {
            DropdownEvent::Ignored => None,
            DropdownEvent::Selected(v) => Some(parse_value(&v)),
            _ => Some(None),
        }
    }

    /// Cursor tracking. Returns true when a redraw is needed.
    pub fn handle_cursor_moved(&mut self, px: f32, py: f32) -> bool {
        let was_hover = self.pill.is_some_and(|p| p.contains(self.cursor.0, self.cursor.1));
        self.cursor = (px, py);
        let is_hover = self.pill.is_some_and(|p| p.contains(px, py));
        let row = self.dropdown.handle_hover(px, py);
        let effort = self.effort.handle_cursor_moved(px, py);
        row || effort || was_hover != is_hover
    }

    /// Wheel while hovering the dropdown.
    pub fn handle_scroll(&mut self, lines: isize) -> bool {
        if self.effort.is_open() {
            return self.effort.handle_scroll(lines);
        }
        if !self.dropdown.open {
            return false;
        }
        self.dropdown.handle_scroll(self.cursor.0, self.cursor.1, lines);
        // Swallow wheel while open so the terminal below does not scroll.
        true
    }
}

/// Spawn defaults seeded from the persisted model choice in `studio.toml`.
pub fn spawn_defaults_from_profile() -> SpawnOptions {
    let profile = StudioProfile::load_or_default();
    let (provider, model) = ModelPicker::restore_from_profile(&profile);
    // Only an explicit pick overrides jcode's own config for new panes.
    let env = profile
        .last_effort
        .as_deref()
        .and_then(effort_picker::normalize)
        .map(|l| effort_picker::spawn_env(l).into_iter().collect())
        .unwrap_or_default();
    SpawnOptions { provider, model, env, ..Default::default() }
}

/// Workspace glue: keeps the hooks in `workspace/mod.rs` to one-liners.
impl Workspace {
    /// The session, not the last spawn preference, owns the visible model.
    pub(super) fn displayed_model(&self) -> (Option<String>, Option<String>) {
        let id = self.active_pane_id();
        if let Some(PaneKind::Terminal(tp)) = self.panes.get(&id).map(|p| &p.kind) {
            if let Some(session) = super::session_store::pane_session(id) {
                if let Some(live) = super::harness::timeline(&session, Some(&tp.event_proxy)) {
                    let provider = live.provider_key.as_deref().map(|p| {
                        p.strip_suffix("-oauth").unwrap_or(p).to_string()
                    });
                    return (provider, live.model.clone());
                }
                // Do not present another pane's saved model while this session loads.
                return (None, None);
            }
        }
        (self.spawn_defaults.provider.clone(), self.spawn_defaults.model.clone())
    }

    fn wake_proxy(&self) -> Option<EventProxy> {
        self.panes.values().find_map(|p| match &p.kind {
            PaneKind::Terminal(tp) => Some(tp.event_proxy.clone()),
            PaneKind::Info(_) => None,
        })
    }

    /// Reserve the top-bar slot before `tab_bar.build`.
    pub fn reserve_model_pill(&mut self, cw: f32) {
        let (provider, model) = self.displayed_model();
        let w = self.model_picker.desired_width(
            provider.as_deref(),
            model.as_deref(),
            cw,
        );
        self.tab_bar.reserve_right_slot(w);
    }

    /// Draw the pill into the reserved slot after `tab_bar.build`.
    pub fn build_model_pill(
        &mut self,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        let Some(slot) = self.tab_bar.right_slot().filter(|s| s.width > 0.0) else {
            self.model_picker.pill = None;
            self.model_picker.effort.pill = None;
            return;
        };
        let text_y = (slot.y + (slot.height - ch) * 0.5).round();
        let (provider, model) = self.displayed_model();
        self.model_picker.build(
            slot,
            text_y,
            provider.as_deref(),
            model.as_deref(),
            cw,
            ch,
            pal,
            &mut overlay.rects,
            &mut overlay.text,
        );
    }

    /// Draw the dropdown last so it sits above all other chrome.
    pub fn build_model_popup(
        &mut self,
        window_size: &SizeInfo,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        if !self.tab_bar_visible() {
            self.model_picker.pill = None;
        }
        let (cw, ch) = self.ui_metrics(window_size);
        self.model_picker.build_popup(
            window_size.width(),
            window_size.height(),
            cw,
            ch,
            pal,
            &mut overlay.rects,
            &mut overlay.text,
        );
    }

    /// Open or close the picker (keyboard shortcut).
    pub fn toggle_model_picker(&mut self) {
        self.model_picker.shortcut_down = Some("m");
        let wake = self.wake_proxy();
        let (provider, model) = self.displayed_model();
        self.model_picker.toggle(provider.as_deref(), model.as_deref(), wake);
    }

    /// Open or close the effort dropdown (keyboard shortcut).
    pub fn toggle_effort_picker(&mut self) {
        self.model_picker.shortcut_down = Some("e");
        let (provider, _) = self.displayed_model();
        self.model_picker.toggle_effort(provider.as_deref());
    }

    /// Apply a picked effort: the focused jcode pane switches via `/effort`, new panes get the
    /// env override, and it is persisted.
    pub fn apply_effort_choice(&mut self, level: &str) {
        let Some(level) = effort_picker::normalize(level) else { return };
        self.model_picker.effort.picked = Some(level);
        self.profile.last_effort = Some(level.to_string());
        self.spawn_defaults.env.retain(|k, _| {
            k != effort_picker::ANTHROPIC_ENV && k != effort_picker::OPENAI_ENV
        });
        self.spawn_defaults.env.extend(effort_picker::spawn_env(level));
        let mut on_disk = StudioProfile::load_or_default();
        on_disk.last_effort = Some(level.to_string());
        if let Err(err) = on_disk.save() {
            log::warn!("failed to persist effort choice: {err}");
        }
        if let Some(tp) = self.active_terminal_pane_mut() {
            let _ = tp.notifier.0.send(Msg::Input(effort_picker::effort_command(level).into()));
        }
    }

    /// Mouse press hook. Returns true when the picker consumed the click.
    pub fn model_picker_click(&mut self, px: f32, py: f32) -> bool {
        let (provider, model) = self.displayed_model();
        let (consumed, level) = self.model_picker.handle_effort_click(px, py, provider.as_deref());
        if let Some(level) = level {
            self.apply_effort_choice(&level);
        }
        if consumed {
            return true;
        }
        let wake = self.wake_proxy();
        let (consumed, choice) =
            self.model_picker.handle_click(px, py, provider.as_deref(), model.as_deref(), wake);
        if let Some(choice) = choice {
            self.apply_model_choice(choice);
        }
        consumed
    }

    /// Release hook: swallow the release of a key whose press opened a picker, even when the
    /// modifiers were let go first (kitty keyboard protocol would forward it to jcode).
    pub fn picker_key_release(&mut self, key: &Key) -> bool {
        let hit = matches!((self.model_picker.shortcut_down, key),
            (Some(k), Key::Character(c)) if c.eq_ignore_ascii_case(k));
        if hit {
            self.model_picker.shortcut_down = None;
        }
        hit
    }

    /// Key press hook while the picker is open. Returns true when consumed.
    pub fn model_picker_key(&mut self, key: &Key, mods: &ModifiersState) -> bool {
        if !self.model_picker.is_open() {
            return false;
        }
        // Picker shortcuts switch menus even while one is open.
        // (Rebindable: keybinds `model_picker` / `effort_picker`, default Ctrl+Shift+M / E.)
        use crate::workspace::keybinds::Action;
        match self.keybind_action_for_key(key, mods) {
            Some(Action::ModelPicker) => {
                self.toggle_model_picker();
                return true;
            },
            Some(Action::EffortPicker) => {
                self.toggle_effort_picker();
                return true;
            },
            _ => {},
        }
        if self.model_picker.effort.is_open() {
            return match self.model_picker.effort.handle_key(key, mods.control_key() || mods.alt_key()) {
                None => false,
                Some(level) => {
                    if let Some(level) = level {
                        self.apply_effort_choice(&level);
                    }
                    true
                },
            };
        }
        match self.model_picker.handle_key(key, mods.control_key() || mods.alt_key()) {
            None => false,
            Some(choice) => {
                if let Some(choice) = choice {
                    self.apply_model_choice(choice);
                }
                true
            },
        }
    }

    /// Cursor hook. Returns true when a redraw is needed.
    pub fn model_picker_hover(&mut self, px: f32, py: f32) -> bool {
        self.model_picker.handle_cursor_moved(px, py)
    }

    /// Wheel hook. Returns true when consumed.
    pub fn model_picker_scroll(&mut self, delta: MouseScrollDelta) -> bool {
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => -(y.round() as isize) * 2,
            MouseScrollDelta::PixelDelta(pos) => -(pos.y / 16.0).round() as isize,
        };
        self.model_picker.handle_scroll(lines)
    }

    /// Apply a picked model: new panes use it, it is persisted, and the focused jcode pane
    /// switches via `/model`.
    pub fn apply_model_choice(&mut self, choice: ModelChoice) {
        self.spawn_defaults.provider = Some(choice.provider.clone());
        self.spawn_defaults.model = Some(choice.model.clone());
        self.profile.last_provider = Some(choice.provider.clone());
        self.profile.last_model = Some(choice.model.clone());
        // Persist only the model fields so unsaved studio tweaks are not written implicitly.
        let mut on_disk = StudioProfile::load_or_default();
        on_disk.last_provider = Some(choice.provider);
        on_disk.last_model = Some(choice.model.clone());
        if let Err(err) = on_disk.save() {
            log::warn!("failed to persist model choice: {err}");
        }
        if let Some(tp) = self.active_terminal_pane_mut() {
            let _ = tp.notifier.0.send(Msg::Input(model_command(&choice.model).into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::models::ProviderModels;

    fn cat() -> ModelCatalog {
        ModelCatalog {
            providers: vec![
                ProviderModels {
                    id: "claude".into(),
                    label: "Anthropic/Claude".into(),
                    selected_model: Some("opus".into()),
                    models: vec!["opus".into(), "sonnet".into()],
                },
                ProviderModels {
                    id: "antigravity".into(),
                    label: "Google (Antigravity)".into(),
                    selected_model: None,
                    models: vec!["gemini".into()],
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn labels_and_items() {
        let c = cat();
        assert_eq!(pill_label(Some("claude"), Some("sonnet"), &c), "Claude \u{b7} sonnet");
        assert_eq!(pill_label(None, Some("gemini"), &c), "Antigravity \u{b7} gemini");
        assert_eq!(pill_label(None, None, &c), "Model \u{b7} default");
        assert_eq!(pill_label(Some("claude"), Some("claude-opus-5-5"), &c), "Claude \u{b7} opus-5-5");
        assert_eq!(pill_label(Some("openai-oauth"), Some("gpt-6"), &c), "OpenAI \u{b7} gpt-6");
        assert_eq!(friendly_provider("claude-oauth"), "Claude");
        assert_eq!(friendly_provider("my-custom_provider"), "My Custom Provider");
        assert_eq!(short_model("Claude", "claude"), "claude");
        let items = build_items(&c, Some("claude"), Some("sonnet"));
        assert_eq!(items.len(), 5);
        assert!(matches!(&items[2], DropdownItem::Option { selected: true, .. }));
        assert!(matches!(&items[1], DropdownItem::Option { detail: Some(_), selected: false, .. }));
        let DropdownItem::Option { value, .. } = &items[4] else { panic!() };
        assert_eq!(
            parse_value(value),
            Some(ModelChoice { provider: "antigravity".into(), model: "gemini".into() })
        );
        assert_eq!(model_command("gpt-6"), b"/model gpt-6\r".to_vec());
    }

    #[test]
    fn only_one_dropdown_open() {
        let pal = StudioProfile::default().palette();
        let catalog: SharedCatalog = Default::default();
        // Opening the model list may refresh the catalog; a recent attempt means no jcode runs.
        models::lock(&catalog).last_attempt = Some(std::time::Instant::now());
        let mut p = ModelPicker {
            catalog,
            dropdown: Dropdown::new("Search models..."),
            effort: EffortPicker::default(),
            pill: None,
            seen_generation: 0,
            cursor: (0.0, 0.0),
            label_cache: None,
            shortcut_down: None,
        };
        let (mut r, mut t) = (Vec::new(), Vec::new());
        let slot = PaneRect::new(600.0, 4.0, 400.0, 24.0);
        p.build(slot, 8.0, Some("claude"), Some("opus"), 8.0, 16.0, &pal, &mut r, &mut t);
        let (model_pill, effort_pill) = (p.pill.unwrap(), p.effort.pill.unwrap());
        assert!(effort_pill.x + effort_pill.width <= model_pill.x, "effort pill sits left of model");

        p.toggle_effort(Some("claude"));
        assert!(p.effort.is_open() && !p.dropdown.open);
        // Clicking the model pill while effort is open switches menus.
        let (mx, my) = model_pill.center();
        assert_eq!(p.handle_effort_click(mx, my, Some("claude")), (false, None));
        p.handle_click(mx, my, Some("claude"), Some("opus"), None);
        assert!(p.dropdown.open && !p.effort.is_open());
        // And the effort pill closes the model menu.
        let (ex, ey) = effort_pill.center();
        assert_eq!(p.handle_effort_click(ex, ey, Some("claude")), (true, None));
        assert!(p.effort.is_open() && !p.dropdown.open);
        assert!(p.is_open());
    }

    #[test]
    fn pill_frame_cost_is_small() {
        let pal = StudioProfile::default().palette();
        let catalog: SharedCatalog = Default::default();
        *models::lock(&catalog) = cat();
        let mut p = ModelPicker {
            catalog,
            dropdown: Dropdown::new("Search models..."),
            effort: EffortPicker::default(),
            pill: None,
            seen_generation: 0,
            cursor: (0.0, 0.0),
            label_cache: None,
            shortcut_down: None,
        };
        let slot = PaneRect::new(600.0, 4.0, 400.0, 24.0);
        let (mut r, mut t) = (Vec::new(), Vec::new());
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            r.clear();
            t.clear();
            p.desired_width(Some("claude"), Some("sonnet"), 8.0);
            p.build(slot, 8.0, Some("claude"), Some("sonnet"), 8.0, 16.0, &pal, &mut r, &mut t);
        }
        let per_frame = start.elapsed() / 1000;
        eprintln!("pills: {} rects, {} text lines, {per_frame:?}/frame", r.len(), t.len());
        // 5 text lines: model icon, label, arrow, effort label, effort arrow.
        assert!(r.len() <= 40 && t.len() <= 5, "rects={} text={}", r.len(), t.len());
        assert!(per_frame < std::time::Duration::from_micros(500), "{per_frame:?}");
    }
}
