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

pub struct ModelPicker {
    pub catalog: SharedCatalog,
    pub dropdown: Dropdown,
    /// Pill rect from the last frame.
    pub pill: Option<PaneRect>,
    seen_generation: u64,
    cursor: (f32, f32),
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
        Self { catalog, dropdown, pill: None, seen_generation: 0, cursor: (0.0, 0.0) }
    }
}

/// Text shown in the pill.
pub fn pill_label(provider: Option<&str>, model: Option<&str>, cat: &ModelCatalog) -> String {
    let provider_label = |id: &str| {
        cat.provider(id).map(|p| short_provider(&p.label)).unwrap_or_else(|| id.to_string())
    };
    match (provider, model) {
        (Some(p), Some(m)) => format!("{} \u{b7} {m}", provider_label(p)),
        (None, Some(m)) => match cat.provider_for_model(m, None) {
            Some(p) => format!("{} \u{b7} {m}", provider_label(p)),
            None => m.to_string(),
        },
        (Some(p), None) => format!("{} \u{b7} default", provider_label(p)),
        (None, None) => "Model \u{b7} default".to_string(),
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

impl ModelPicker {
    pub fn is_open(&self) -> bool {
        self.dropdown.open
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

    /// Width to reserve in the top bar for the pill.
    pub fn desired_width(&self, provider: Option<&str>, model: Option<&str>, cw: f32) -> f32 {
        let label = pill_label(provider, model, &models::lock(&self.catalog));
        let chars = label.chars().count().min(40) + 2;
        (chars as f32 * cw.max(1.0) + 16.0).round()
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
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        let (label, loading) = {
            let cat = models::lock(&self.catalog);
            if self.dropdown.open && cat.generation != self.seen_generation {
                self.dropdown.set_items(build_items(&cat, provider, model));
                self.dropdown.empty_hint = Self::empty_hint(&cat);
            }
            self.seen_generation = cat.generation;
            (pill_label(provider, model, &cat), cat.loading)
        };

        let cw1 = cw.max(1.0);
        let pad = 8.0;
        let arrow = if self.dropdown.open { "^" } else { "v" };
        let max_chars = (((slot.width - pad * 2.0) / cw1).floor() as usize).saturating_sub(2);
        if max_chars < 4 {
            self.pill = None;
            return;
        }
        let mut shown: String = label.chars().take(max_chars).collect();
        if label.chars().count() > max_chars {
            shown.pop();
            shown.push('~');
        }
        let w = ((shown.chars().count() + 2) as f32 * cw1 + pad * 2.0).round().min(slot.width);
        let pill = PaneRect::new((slot.x + slot.width - w).round(), slot.y, w, slot.height);
        let hovered = pill.contains(self.cursor.0, self.cursor.1);
        let bg = if self.dropdown.open || hovered { pal.pill_active_bg } else { pal.pill_bg };
        let border = if self.dropdown.open { pal.border_focus } else { pal.border };
        chrome::rounded_outline(rects, pill, border, bg);
        text.push(OverlayTextLine {
            x: (pill.x + pad).round(),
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
        let Some(pill) = self.pill.filter(|_| self.dropdown.open) else {
            if self.pill.is_none() {
                self.dropdown.close();
            }
            return;
        };
        let mut popup_text = Vec::new();
        self.dropdown.build(pill, win_w, win_h, cw, ch, pal, rects, &mut popup_text);
        let b = self.dropdown.bounds;
        text.retain(|t| {
            let w = t.text.chars().count() as f32 * cw;
            t.y + ch <= b.y - 1.0 || t.y >= b.y + b.height + 3.0 || t.x + w <= b.x - 1.0 || t.x >= b.x + b.width + 2.0
        });
        text.extend(popup_text);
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
        row || was_hover != is_hover || (self.dropdown.open && self.dropdown.bounds.contains(px, py))
    }

    /// Wheel while hovering the dropdown.
    pub fn handle_scroll(&mut self, lines: isize) -> bool {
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
    let (provider, model) = ModelPicker::restore_from_profile(&StudioProfile::load_or_default());
    SpawnOptions { provider, model, ..Default::default() }
}

/// Workspace glue: keeps the hooks in `workspace/mod.rs` to one-liners.
impl Workspace {
    fn wake_proxy(&self) -> Option<EventProxy> {
        self.panes.values().find_map(|p| match &p.kind {
            PaneKind::Terminal(tp) => Some(tp.event_proxy.clone()),
            PaneKind::Info(_) => None,
        })
    }

    /// Reserve the top-bar slot before `tab_bar.build`.
    pub fn reserve_model_pill(&mut self, cw: f32) {
        let w = self.model_picker.desired_width(
            self.spawn_defaults.provider.as_deref(),
            self.spawn_defaults.model.as_deref(),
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
            return;
        };
        let text_y = (slot.y + (slot.height - ch) * 0.5).round();
        self.model_picker.build(
            slot,
            text_y,
            self.spawn_defaults.provider.as_deref(),
            self.spawn_defaults.model.as_deref(),
            cw,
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
        self.model_picker.build_popup(
            window_size.width(),
            window_size.height(),
            window_size.cell_width(),
            window_size.cell_height(),
            pal,
            &mut overlay.rects,
            &mut overlay.text,
        );
    }

    /// Open or close the picker (keyboard shortcut).
    pub fn toggle_model_picker(&mut self) {
        let wake = self.wake_proxy();
        let provider = self.spawn_defaults.provider.clone();
        let model = self.spawn_defaults.model.clone();
        self.model_picker.toggle(provider.as_deref(), model.as_deref(), wake);
    }

    /// Mouse press hook. Returns true when the picker consumed the click.
    pub fn model_picker_click(&mut self, px: f32, py: f32) -> bool {
        let wake = self.wake_proxy();
        let provider = self.spawn_defaults.provider.clone();
        let model = self.spawn_defaults.model.clone();
        let (consumed, choice) =
            self.model_picker.handle_click(px, py, provider.as_deref(), model.as_deref(), wake);
        if let Some(choice) = choice {
            self.apply_model_choice(choice);
        }
        consumed
    }

    /// Key press hook while the picker is open. Returns true when consumed.
    pub fn model_picker_key(&mut self, key: &Key, mods: &ModifiersState) -> bool {
        if !self.model_picker.is_open() {
            return false;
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
}
