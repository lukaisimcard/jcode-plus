//! Named, rebindable jcode+ shortcuts.
//!
//! A static registry of actions (id, friendly label, category, default chords), a `Chord`
//! type with parse/format ("Ctrl+Shift+T"), and a `Keymap` that resolves a chord to its
//! action in O(1). The keymap is rebuilt only when the user's overrides change. Overrides
//! live in `StudioProfile::keybinds` (action id -> chord strings, empty list = unbound).

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use winit::event::KeyEvent;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

/// User overrides persisted in studio.toml: action id -> chords. Missing = defaults.
pub type Overrides = BTreeMap<String, Vec<String>>;

/// Physical-ish key of a chord, independent of Shift (letters are stored lowercase and
/// shifted US symbols map to their base key, so Ctrl+Shift+\ and Ctrl+| are the same chord).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChordKey {
    Char(char),
    F(u8),
    Left,
    Right,
    Up,
    Down,
    Tab,
    Enter,
    Space,
    Esc,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
}

/// Base (unshifted) key for a character on a US layout.
fn base_char(c: char) -> char {
    match c {
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        ')' => '0',
        '_' => '-',
        '+' => '=',
        '{' => '[',
        '}' => ']',
        '|' => '\\',
        ':' => ';',
        '"' => '\'',
        '<' => ',',
        '>' => '.',
        '?' => '/',
        '~' => '`',
        c => c.to_ascii_lowercase(),
    }
}

impl ChordKey {
    pub fn name(self) -> String {
        match self {
            Self::Char(c) => c.to_ascii_uppercase().to_string(),
            Self::F(n) => format!("F{n}"),
            Self::Left => "Left".into(),
            Self::Right => "Right".into(),
            Self::Up => "Up".into(),
            Self::Down => "Down".into(),
            Self::Tab => "Tab".into(),
            Self::Enter => "Enter".into(),
            Self::Space => "Space".into(),
            Self::Esc => "Esc".into(),
            Self::Backspace => "Backspace".into(),
            Self::Delete => "Delete".into(),
            Self::Insert => "Insert".into(),
            Self::Home => "Home".into(),
            Self::End => "End".into(),
            Self::PageUp => "PgUp".into(),
            Self::PageDown => "PgDn".into(),
        }
    }

    /// Parse a key token. Returns the key and whether the token implies Shift ("?" = Shift+/).
    fn parse(token: &str) -> Option<(Self, bool)> {
        let mut chars = token.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if c.is_whitespace() {
                return Some((Self::Space, false));
            }
            let base = base_char(c);
            let implies_shift = base != c && !c.is_ascii_alphabetic();
            return Some((Self::Char(base), implies_shift));
        }
        let lower = token.to_ascii_lowercase();
        let key = match lower.as_str() {
            "left" | "arrowleft" => Self::Left,
            "right" | "arrowright" => Self::Right,
            "up" | "arrowup" => Self::Up,
            "down" | "arrowdown" => Self::Down,
            "tab" => Self::Tab,
            "enter" | "return" => Self::Enter,
            "space" => Self::Space,
            "esc" | "escape" => Self::Esc,
            "backspace" => Self::Backspace,
            "delete" | "del" => Self::Delete,
            "insert" | "ins" => Self::Insert,
            "home" => Self::Home,
            "end" => Self::End,
            "pgup" | "pageup" => Self::PageUp,
            "pgdn" | "pagedown" => Self::PageDown,
            "plus" => return Some((Self::Char('='), true)),
            "minus" => Self::Char('-'),
            f if f.starts_with('f') => {
                let n: u8 = f[1..].parse().ok()?;
                if !(1..=24).contains(&n) {
                    return None;
                }
                Self::F(n)
            },
            _ => return None,
        };
        Some((key, false))
    }

    fn from_key(key: &Key) -> Option<Self> {
        Some(match key {
            Key::Character(s) => {
                let mut chars = s.chars();
                let c = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                if c == ' ' { Self::Space } else { Self::Char(base_char(c)) }
            },
            Key::Named(named) => match named {
                NamedKey::ArrowLeft => Self::Left,
                NamedKey::ArrowRight => Self::Right,
                NamedKey::ArrowUp => Self::Up,
                NamedKey::ArrowDown => Self::Down,
                NamedKey::Tab => Self::Tab,
                NamedKey::Enter => Self::Enter,
                NamedKey::Space => Self::Space,
                NamedKey::Escape => Self::Esc,
                NamedKey::Backspace => Self::Backspace,
                NamedKey::Delete => Self::Delete,
                NamedKey::Insert => Self::Insert,
                NamedKey::Home => Self::Home,
                NamedKey::End => Self::End,
                NamedKey::PageUp => Self::PageUp,
                NamedKey::PageDown => Self::PageDown,
                NamedKey::F1 => Self::F(1),
                NamedKey::F2 => Self::F(2),
                NamedKey::F3 => Self::F(3),
                NamedKey::F4 => Self::F(4),
                NamedKey::F5 => Self::F(5),
                NamedKey::F6 => Self::F(6),
                NamedKey::F7 => Self::F(7),
                NamedKey::F8 => Self::F(8),
                NamedKey::F9 => Self::F(9),
                NamedKey::F10 => Self::F(10),
                NamedKey::F11 => Self::F(11),
                NamedKey::F12 => Self::F(12),
                _ => return None,
            },
            _ => return None,
        })
    }
}

/// Whether `key` is a bare modifier press (ignored while capturing a new shortcut).
pub fn is_modifier_key(key: &Key) -> bool {
    matches!(
        key,
        Key::Named(
            NamedKey::Shift
                | NamedKey::Control
                | NamedKey::Alt
                | NamedKey::AltGraph
                | NamedKey::Super
                | NamedKey::Meta
                | NamedKey::Hyper
                | NamedKey::CapsLock
                | NamedKey::NumLock
        )
    )
}

/// Key plus modifiers, e.g. Ctrl+Shift+T.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    pub key: ChordKey,
}

impl Chord {
    pub fn from_key(key: &Key, mods: &ModifiersState) -> Option<Self> {
        Some(Self {
            ctrl: mods.control_key(),
            alt: mods.alt_key(),
            shift: mods.shift_key(),
            super_key: mods.super_key(),
            key: ChordKey::from_key(key)?,
        })
    }

    /// Chord of a live key press. Prefers the layout key without modifiers so Ctrl+Shift+\
    /// resolves the same on every layout that has the key.
    pub fn from_event(ev: &KeyEvent, mods: &ModifiersState) -> Option<Self> {
        let base = ev.key_without_modifiers();
        let key = if matches!(base, Key::Character(_)) { &base } else { &ev.logical_key };
        Self::from_key(key, mods).or_else(|| Self::from_key(&ev.logical_key, mods))
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        let (mods_part, key_part) = if s == "+" {
            ("", "+")
        } else if let Some(m) = s.strip_suffix("++") {
            (m, "+")
        } else {
            match s.rsplit_once('+') {
                Some((m, k)) => (m, k.trim()),
                None => ("", s),
            }
        };
        let (key, implied_shift) = ChordKey::parse(key_part)?;
        let mut chord = Self { ctrl: false, alt: false, shift: implied_shift, super_key: false, key };
        for m in mods_part.split('+').map(str::trim).filter(|m| !m.is_empty()) {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "ctl" => chord.ctrl = true,
                "alt" | "option" | "opt" => chord.alt = true,
                "shift" => chord.shift = true,
                "super" | "win" | "windows" | "cmd" | "command" | "meta" => chord.super_key = true,
                _ => return None,
            }
        }
        Some(chord)
    }

    /// Key cap labels in display order, e.g. ["Ctrl", "Shift", "T"].
    pub fn parts(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(5);
        if self.ctrl {
            out.push("Ctrl".to_string());
        }
        if self.alt {
            out.push("Alt".to_string());
        }
        if self.shift {
            out.push("Shift".to_string());
        }
        if self.super_key {
            out.push("Win".to_string());
        }
        if self.shift && self.key == ChordKey::Char('=') {
            // Friendlier than "Shift+="; parses back to the same chord.
            out.retain(|p| p != "Shift");
            out.push("+".to_string());
            return out;
        }
        out.push(self.key.name());
        out
    }

    /// Whether this chord is safe to bind (would not swallow normal typing or navigation).
    pub fn is_bindable(&self) -> bool {
        self.ctrl || self.alt || self.super_key || matches!(self.key, ChordKey::F(_))
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.parts().join("+"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Tabs,
    Panes,
    View,
    Agent,
}

impl Category {
    pub const ALL: [Category; 4] = [Self::Tabs, Self::Panes, Self::View, Self::Agent];

    pub fn label(self) -> &'static str {
        match self {
            Self::Tabs => "Tabs",
            Self::Panes => "Panes and Splits",
            Self::View => "View and Zoom",
            Self::Agent => "jcode Agent",
        }
    }
}

/// Every rebindable workspace action. Order must match `ACTIONS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    NewTab,
    ClosePane,
    NextTab,
    PrevTab,
    MoveTabLeft,
    MoveTabRight,
    CycleTabSort,
    TabToNewWindow,
    TabToOtherWindow,
    MergeAllWindows,
    SplitRight,
    SplitDown,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    SwapLeft,
    SwapRight,
    SwapUp,
    SwapDown,
    DetachPane,
    AttachToWindow,
    ToggleSidebar,
    OpenSessions,
    OpenSettings,
    OpenShortcuts,
    OpenTokens,
    OpenSkills,
    OpenPlugins,
    CheatSheet,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    UiScale,
    CycleTheme,
    ToggleWheelMode,
    ModelPicker,
    EffortPicker,
    StopResponse,
    QueueMessage,
    CompactThread,
    CopyImage,
    JumpToFinished,
    ToggleAgentNotify,
    CopyLastCodeBlock,
    CopyCodeBlockAtMouse,
    OpenImage,
    CodeBlockPicker,
    Dictate,
    ToggleHarness,
}

pub struct ActionSpec {
    pub action: Action,
    pub id: &'static str,
    pub label: &'static str,
    pub category: Category,
    pub defaults: &'static [&'static str],
}

const fn spec(
    action: Action,
    id: &'static str,
    label: &'static str,
    category: Category,
    defaults: &'static [&'static str],
) -> ActionSpec {
    ActionSpec { action, id, label, category, defaults }
}

use Action as A;
use Category as C;

pub static ACTIONS: &[ActionSpec] = &[
    spec(A::NewTab, "new_tab", "New tab", C::Tabs, &["Ctrl+Shift+T"]),
    spec(A::ClosePane, "close_pane", "Close pane or tab", C::Tabs, &["Ctrl+Shift+W"]),
    spec(A::NextTab, "next_tab", "Next tab", C::Tabs, &["Ctrl+Tab"]),
    spec(A::PrevTab, "prev_tab", "Previous tab", C::Tabs, &["Ctrl+Shift+Tab"]),
    spec(A::MoveTabLeft, "move_tab_left", "Move tab left", C::Tabs, &["Alt+Shift+Left"]),
    spec(A::MoveTabRight, "move_tab_right", "Move tab right", C::Tabs, &["Alt+Shift+Right"]),
    spec(A::CycleTabSort, "cycle_tab_sort", "Cycle tab sort order", C::Tabs, &["Ctrl+Shift+S"]),
    spec(A::TabToNewWindow, "tab_to_new_window", "Move tab to a new window", C::Tabs, &[]),
    spec(A::TabToOtherWindow, "tab_to_other_window", "Merge tab into another window", C::Tabs, &[]),
    spec(A::MergeAllWindows, "merge_all_windows", "Merge all windows into this one", C::Tabs, &[]),
    spec(A::SplitRight, "split_right", "Split right", C::Panes, &["Ctrl+Shift+\\"]),
    spec(A::SplitDown, "split_down", "Split down", C::Panes, &["Ctrl+Shift+-"]),
    spec(A::FocusLeft, "focus_left", "Focus pane left (or previous tab)", C::Panes, &["Ctrl+Shift+Left"]),
    spec(A::FocusRight, "focus_right", "Focus pane right (or next tab)", C::Panes, &["Ctrl+Shift+Right"]),
    spec(A::FocusUp, "focus_up", "Focus pane above", C::Panes, &["Ctrl+Shift+Up"]),
    spec(A::FocusDown, "focus_down", "Focus pane below", C::Panes, &["Ctrl+Shift+Down"]),
    spec(A::SwapLeft, "swap_left", "Swap pane left", C::Panes, &["Ctrl+Alt+Shift+Left"]),
    spec(A::SwapRight, "swap_right", "Swap pane right", C::Panes, &["Ctrl+Alt+Shift+Right"]),
    spec(A::SwapUp, "swap_up", "Swap pane up", C::Panes, &["Ctrl+Alt+Shift+Up"]),
    spec(A::SwapDown, "swap_down", "Swap pane down", C::Panes, &["Ctrl+Alt+Shift+Down"]),
    spec(A::DetachPane, "detach_pane", "Pop pane out to a new window", C::Panes, &["Ctrl+Shift+D"]),
    spec(A::AttachToWindow, "attach_to_window", "Send pane to another window", C::Panes, &["Ctrl+Shift+A"]),
    spec(A::ToggleSidebar, "toggle_sidebar", "Show or hide sidebar", C::View, &["Ctrl+Shift+B"]),
    spec(A::OpenSessions, "open_sessions", "Open Sessions view", C::View, &["Ctrl+Shift+I"]),
    spec(A::OpenSettings, "open_settings", "Open Settings", C::View, &["Ctrl+,"]),
    // Ctrl+Shift+K / Ctrl+Shift+J are jcode's transcript scroll keys: leave them to the pane.
    spec(A::OpenShortcuts, "open_shortcuts", "Open Keyboard Shortcuts", C::View, &["Ctrl+Alt+K"]),
    spec(A::OpenTokens, "open_tokens", "Open Tokens view", C::View, &["Ctrl+Shift+O"]),
    spec(A::OpenSkills, "open_skills", "Open Skills view", C::View, &[]),
    spec(A::OpenPlugins, "open_plugins", "Open Plugins view", C::View, &[]),
    spec(A::CheatSheet, "cheat_sheet", "Shortcut cheat sheet", C::View, &["Ctrl+/"]),
    spec(A::ZoomIn, "zoom_in", "Terminal zoom in", C::View, &["Ctrl+=", "Ctrl++"]),
    spec(A::ZoomOut, "zoom_out", "Terminal zoom out", C::View, &["Ctrl+-"]),
    spec(A::ZoomReset, "zoom_reset", "Reset terminal zoom", C::View, &["Ctrl+0"]),
    spec(A::UiScale, "ui_scale", "Cycle UI scale", C::View, &[]),
    spec(A::CycleTheme, "cycle_theme", "Next theme", C::View, &[]),
    spec(A::ToggleWheelMode, "toggle_wheel_mode", "Toggle mouse capture (select text)", C::View, &["Alt+Shift+S"]),
    spec(A::ModelPicker, "model_picker", "Choose model", C::Agent, &["Ctrl+Shift+M"]),
    spec(A::EffortPicker, "effort_picker", "Choose reasoning effort", C::Agent, &["Ctrl+Shift+E"]),
    spec(A::StopResponse, "stop_response", "Stop jcode response", C::Agent, &["Ctrl+Shift+X"]),
    spec(A::QueueMessage, "queue_message", "Queue or send message", C::Agent, &["Ctrl+Shift+Q"]),
    spec(A::CompactThread, "compact_thread", "Compact jcode thread (/compact)", C::Agent, &[]),
    spec(A::CopyImage, "copy_image", "Copy inline image (hovered or newest)", C::View, &["Ctrl+Shift+Y"]),
    spec(A::JumpToFinished, "jump_to_finished", "Jump to last finished jcode pane", C::Agent, &["Ctrl+Alt+J"]),
    spec(A::ToggleAgentNotify, "toggle_agent_notify", "Toggle agent finish notifications", C::Agent, &["Ctrl+Shift+N"]),
    // Not Alt+Y: that is jcode's own copy_selection_toggle.
    spec(A::CopyLastCodeBlock, "copy_last_code_block", "Copy last code block or diff (raw)", C::View, &["Ctrl+Alt+Y"]),
    spec(A::CopyCodeBlockAtMouse, "copy_code_block_at_mouse", "Copy code block or diff under mouse", C::View, &["Alt+Shift+Y"]),
    spec(A::OpenImage, "open_image", "Open inline image in viewer (or Ctrl+Click it)", C::View, &["Alt+O"]),
    spec(A::CodeBlockPicker, "code_block_picker", "Pick a code block or diff to copy (1-9)", C::View, &["Ctrl+Shift+P"]),
    spec(A::Dictate, "dictate", "Dictate a prompt (voice, start/stop)", C::Agent, &["Ctrl+Alt+D"]),
    spec(A::ToggleHarness, "toggle_harness", "Switch jcode pane: terminal / harness view", C::View, &["Ctrl+Shift+H"]),
];

/// Built-in terminal bindings (Alacritty config, not rebindable here). Shown in the cheat
/// sheet and treated as reserved when assigning.
pub static TERMINAL_BINDINGS: &[(&str, &str)] = &[
    ("Copy", "Ctrl+Shift+C"),
    ("Paste", "Ctrl+Shift+V"),
    ("Paste", "Shift+Insert"),
    ("Find in scrollback", "Ctrl+Shift+F"),
    ("Vi mode (keyboard select, y copies)", "Ctrl+Shift+Space"),
    ("Terminal zoom", "Ctrl+Wheel"),
    #[cfg(windows)]
    ("Fullscreen", "Alt+Enter"),
];

/// Cheat-sheet heading for keys handled by jcode itself inside a pane.
#[cfg(windows)]
pub const JCODE_KEYS_HEAD: &str = "Inside jcode (win32-input keys)";
#[cfg(not(windows))]
pub const JCODE_KEYS_HEAD: &str = "Inside jcode";

/// jcode's own chords, passed through to the pane untouched. On Windows ConPTY swallows the
/// kitty keyboard protocol (no CSI u), so jcode+ answers OpenConsole's win32-input-mode
/// (`CSI ?9001h`) instead and modified keys such as Shift+Enter still arrive intact. jcode's
/// Ctrl+Tab model switch is deliberately shadowed by tab switching (use Ctrl+Shift+M).
pub static JCODE_KEYS: &[(&str, &str)] = &[
    ("Interrupt / Stop", "Esc"),
    ("Newline in prompt", "Shift+Enter"),
    ("Scroll transcript", "Ctrl+Shift+K / J"),
    ("Page transcript", "Alt+U / Alt+D"),
];

impl Action {
    pub fn spec(self) -> &'static ActionSpec {
        &ACTIONS[self as usize]
    }

    pub fn id(self) -> &'static str {
        self.spec().id
    }

    pub fn label(self) -> &'static str {
        self.spec().label
    }

    pub fn from_id(id: &str) -> Option<Self> {
        ACTIONS.iter().find(|s| s.id == id).map(|s| s.action)
    }

    pub fn default_chords(self) -> Vec<Chord> {
        self.spec().defaults.iter().filter_map(|s| Chord::parse(s)).collect()
    }
}

/// Resolved bindings: chord -> action (O(1)) and action -> chords.
#[derive(Debug, Default)]
pub struct Keymap {
    /// Overrides this map was built from (`None` = never built).
    source: Option<Overrides>,
    chords: Vec<Vec<Chord>>,
    lookup: HashMap<Chord, Action>,
}

impl Keymap {
    pub fn build(overrides: &Overrides) -> Self {
        for (id, chords) in overrides {
            if Action::from_id(id).is_none() {
                log::warn!("studio.toml keybinds: unknown action \"{id}\" ignored");
            }
            for c in chords.iter().filter(|c| Chord::parse(c).is_none()) {
                log::warn!("studio.toml keybinds: cannot parse \"{c}\" for \"{id}\"");
            }
        }
        let chords: Vec<Vec<Chord>> = ACTIONS
            .iter()
            .map(|s| match overrides.get(s.id) {
                Some(list) => list.iter().filter_map(|c| Chord::parse(c)).collect(),
                None => s.action.default_chords(),
            })
            .collect();
        let mut lookup = HashMap::with_capacity(ACTIONS.len() * 2);
        // User overrides win over a default that (through hand editing) uses the same chord.
        for pass_overridden in [true, false] {
            for (spec, list) in ACTIONS.iter().zip(&chords) {
                if overrides.contains_key(spec.id) != pass_overridden {
                    continue;
                }
                for chord in list {
                    lookup.entry(*chord).or_insert(spec.action);
                }
            }
        }
        Self { source: Some(overrides.clone()), chords, lookup }
    }

    /// Rebuild only when the overrides differ from the ones this map was built from.
    pub fn ensure(&mut self, overrides: &Overrides) {
        if self.source.as_ref() != Some(overrides) {
            *self = Self::build(overrides);
        }
    }

    pub fn lookup(&self, chord: &Chord) -> Option<Action> {
        self.lookup.get(chord).copied()
    }

    pub fn chords(&self, action: Action) -> &[Chord] {
        self.chords.get(action as usize).map_or(&[], Vec::as_slice)
    }

    /// Display text for an action's chords ("Ctrl+Tab / Ctrl+PgDn", or "" when unbound).
    pub fn chord_text(&self, action: Action) -> String {
        self.chords(action).iter().map(Chord::to_string).collect::<Vec<_>>().join(" / ")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOutcome {
    /// Bound; nothing else used the chord.
    Assigned,
    /// The chord already triggers another action (nothing changed).
    Conflict(Action),
    /// The other action now gets this action's previous chords.
    Swapped(Action),
    /// The chord is a built-in terminal binding (nothing changed).
    Reserved(&'static str),
    /// Plain typing / navigation key without Ctrl, Alt or Win.
    NotBindable,
}

/// Built-in terminal binding label that uses `chord`.
pub fn reserved_by(chord: &Chord) -> Option<&'static str> {
    TERMINAL_BINDINGS.iter().find(|(_, c)| Chord::parse(c).as_ref() == Some(chord)).map(|(l, _)| *l)
}

fn set_chords(overrides: &mut Overrides, action: Action, chords: Vec<Chord>) {
    if chords == action.default_chords() {
        overrides.remove(action.id());
    } else {
        overrides.insert(action.id().to_string(), chords.iter().map(Chord::to_string).collect());
    }
}

/// Bind `chord` to `action`. With `confirm` a conflict is resolved by swapping and a reserved
/// terminal chord is taken over; without it the conflict is only reported.
pub fn assign(overrides: &mut Overrides, action: Action, chord: Chord, confirm: bool) -> AssignOutcome {
    if !chord.is_bindable() {
        return AssignOutcome::NotBindable;
    }
    let km = Keymap::build(overrides);
    let old = km.chords(action).to_vec();
    match km.lookup(&chord) {
        Some(a) if a == action => {
            set_chords(overrides, action, vec![chord]);
            AssignOutcome::Assigned
        },
        Some(other) => {
            if !confirm {
                return AssignOutcome::Conflict(other);
            }
            // The other action gives up `chord` and takes over this action's old chords.
            let mut theirs: Vec<Chord> = Vec::new();
            for c in km.chords(other) {
                if *c == chord {
                    theirs.extend(old.iter().copied().filter(|o| *o != chord));
                } else {
                    theirs.push(*c);
                }
            }
            theirs.dedup();
            set_chords(overrides, other, theirs);
            set_chords(overrides, action, vec![chord]);
            AssignOutcome::Swapped(other)
        },
        None => {
            if let Some(label) = reserved_by(&chord).filter(|_| !confirm) {
                return AssignOutcome::Reserved(label);
            }
            set_chords(overrides, action, vec![chord]);
            AssignOutcome::Assigned
        },
    }
}

/// Remove every chord of `action`.
pub fn unbind(overrides: &mut Overrides, action: Action) {
    set_chords(overrides, action, Vec::new());
}

/// Restore the default chords of `action`.
pub fn reset(overrides: &mut Overrides, action: Action) {
    overrides.remove(action.id());
}

pub fn is_customized(overrides: &Overrides, action: Action) -> bool {
    overrides.contains_key(action.id())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> Chord {
        Chord::parse(s).unwrap_or_else(|| panic!("parse {s}"))
    }

    #[test]
    fn registry_order_matches_enum_and_ids_are_unique() {
        for (i, s) in ACTIONS.iter().enumerate() {
            assert_eq!(s.action as usize, i, "{}", s.id);
            assert_eq!(Action::from_id(s.id), Some(s.action));
            for d in s.defaults {
                assert!(Chord::parse(d).is_some(), "default {d} of {} parses", s.id);
            }
        }
        // No two actions share a default chord.
        let km = Keymap::build(&Overrides::new());
        let total: usize = ACTIONS.iter().map(|s| s.defaults.len()).sum();
        assert_eq!(km.lookup.len(), total);
    }

    #[test]
    fn chord_parse_format_roundtrip() {
        for s in [
            "Ctrl+Shift+T",
            "Ctrl+Alt+Shift+Left",
            "Alt+Shift+S",
            "Ctrl+Shift+\\",
            "Ctrl+Shift+-",
            "Ctrl+=",
            "Ctrl+,",
            "Ctrl+/",
            "F1",
            "Ctrl+PgDn",
            "Ctrl+Shift+Tab",
            "Win+Space",
            "Ctrl++",
        ] {
            let chord = c(s);
            assert_eq!(chord.to_string(), s);
            assert_eq!(c(&chord.to_string()), chord);
        }
        // Friendly aliases and shifted symbols.
        assert_eq!(c("control+shift+t"), c("Ctrl+Shift+T"));
        assert_eq!(c("Ctrl++"), c("Ctrl+Shift+="));
        assert_eq!(c("Ctrl+?"), c("Ctrl+Shift+/"));
        assert_eq!(c("ctrl+pagedown"), c("Ctrl+PgDn"));
        assert_eq!(c("Ctrl+Shift+|"), c("Ctrl+Shift+\\"));
        assert!(Chord::parse("").is_none());
        assert!(Chord::parse("Hyper+T").is_none());
        assert!(Chord::parse("Ctrl+F99").is_none());
    }

    #[test]
    fn chord_from_key_normalizes_shifted_symbols() {
        let cs = ModifiersState::CONTROL | ModifiersState::SHIFT;
        let k = |s: &str| Key::Character(s.into());
        assert_eq!(Chord::from_key(&k("T"), &cs), Some(c("Ctrl+Shift+T")));
        assert_eq!(Chord::from_key(&k("|"), &cs), Some(c("Ctrl+Shift+\\")));
        assert_eq!(Chord::from_key(&k("_"), &cs), Some(c("Ctrl+Shift+-")));
        assert_eq!(Chord::from_key(&k("+"), &cs), Some(c("Ctrl+Shift+=")));
        // Numpad plus: no Shift held.
        assert_eq!(Chord::from_key(&k("+"), &ModifiersState::CONTROL), Some(c("Ctrl+=")));
        let left = Key::Named(NamedKey::ArrowLeft);
        let cas = cs | ModifiersState::ALT;
        assert_eq!(Chord::from_key(&left, &cas), Some(c("Ctrl+Alt+Shift+Left")));
        assert_eq!(Chord::from_key(&Key::Named(NamedKey::Shift), &cs), None);
    }

    #[test]
    fn keymap_lookup_defaults_and_overrides() {
        let mut ov = Overrides::new();
        let km = Keymap::build(&ov);
        assert_eq!(km.lookup(&c("Ctrl+Shift+T")), Some(Action::NewTab));
        assert_eq!(km.lookup(&c("Ctrl+Shift+=")), Some(Action::ZoomIn));
        assert_eq!(km.lookup(&c("Ctrl+0")), Some(Action::ZoomReset));
        assert_eq!(km.lookup(&c("Ctrl+Shift+X")), Some(Action::StopResponse));
        assert_eq!(km.lookup(&c("Ctrl+T")), None);

        assert_eq!(assign(&mut ov, Action::NewTab, c("Ctrl+T"), false), AssignOutcome::Assigned);
        let mut km = Keymap::default();
        km.ensure(&ov);
        assert_eq!(km.lookup(&c("Ctrl+T")), Some(Action::NewTab));
        assert_eq!(km.lookup(&c("Ctrl+Shift+T")), None);
        assert_eq!(ov.get("new_tab"), Some(&vec!["Ctrl+T".to_string()]));

        // Assigning the default back drops the override.
        assign(&mut ov, Action::NewTab, c("Ctrl+Shift+T"), false);
        assert!(ov.is_empty());

        unbind(&mut ov, Action::ToggleSidebar);
        km.ensure(&ov);
        assert_eq!(km.lookup(&c("Ctrl+Shift+B")), None);
        assert!(km.chords(Action::ToggleSidebar).is_empty());
        reset(&mut ov, Action::ToggleSidebar);
        km.ensure(&ov);
        assert_eq!(km.lookup(&c("Ctrl+Shift+B")), Some(Action::ToggleSidebar));
    }

    #[test]
    fn conflict_then_swap() {
        let mut ov = Overrides::new();
        // Ctrl+Shift+W belongs to Close; asking for it on New tab is a conflict first.
        assert_eq!(
            assign(&mut ov, Action::NewTab, c("Ctrl+Shift+W"), false),
            AssignOutcome::Conflict(Action::ClosePane)
        );
        assert!(ov.is_empty(), "conflict must not change anything");
        assert_eq!(
            assign(&mut ov, Action::NewTab, c("Ctrl+Shift+W"), true),
            AssignOutcome::Swapped(Action::ClosePane)
        );
        let km = Keymap::build(&ov);
        assert_eq!(km.lookup(&c("Ctrl+Shift+W")), Some(Action::NewTab));
        assert_eq!(km.lookup(&c("Ctrl+Shift+T")), Some(Action::ClosePane));

        // Multi-chord action keeps its other chord when one is stolen.
        let mut ov = Overrides::new();
        assign(&mut ov, Action::ModelPicker, c("Ctrl+Shift+="), true);
        let km = Keymap::build(&ov);
        assert_eq!(km.chords(Action::ZoomIn), &[c("Ctrl+="), c("Ctrl+Shift+M")]);
        assert_eq!(km.lookup(&c("Ctrl+Shift+=")), Some(Action::ModelPicker));
        assert_eq!(km.lookup(&c("Ctrl+Shift+M")), Some(Action::ZoomIn));
    }

    #[test]
    fn reserved_and_unbindable_chords() {
        // jcode's own keys must reach the pane: no default workspace action may claim them.
        let jcode = [
            "Ctrl+Shift+K", "Ctrl+Shift+J", "Shift+Enter", "Alt+U", "Alt+D",
            // jcode defaults (jcode-base config/default_file.rs).
            "Alt+Y", "Alt+H", "Alt+J", "Alt+K", "Alt+L", "Alt+M", "Alt+T", "Alt+S", "Alt+G", "Alt+I",
            "Alt+N", "Alt+C", "Alt+Shift+M",
        ];
        for s in ACTIONS {
            for d in s.defaults {
                assert!(!jcode.iter().any(|j| c(j) == c(d)), "{} steals jcode chord {d}", s.id);
            }
        }
        // Built-in terminal chords are not shadowed by a default action either.
        for (label, keys) in TERMINAL_BINDINGS {
            if let Some(chord) = Chord::parse(keys) {
                let km = Keymap::build(&Overrides::new());
                assert_eq!(km.lookup(&chord), None, "{label} shadowed");
            }
        }

        let mut ov = Overrides::new();
        assert_eq!(assign(&mut ov, Action::NewTab, c("Ctrl+Shift+C"), false), AssignOutcome::Reserved("Copy"));
        assert!(ov.is_empty());
        assert_eq!(assign(&mut ov, Action::NewTab, c("Ctrl+Shift+C"), true), AssignOutcome::Assigned);
        assert_eq!(assign(&mut ov, Action::NewTab, c("T"), true), AssignOutcome::NotBindable);
        assert_eq!(assign(&mut ov, Action::NewTab, c("Shift+T"), true), AssignOutcome::NotBindable);
        assert_eq!(assign(&mut ov, Action::NewTab, c("F5"), false), AssignOutcome::Assigned);
    }

    #[test]
    fn ensure_rebuilds_only_on_change() {
        let ov = Overrides::new();
        let mut km = Keymap::default();
        assert!(km.lookup(&c("Ctrl+Shift+T")).is_none());
        km.ensure(&ov);
        let ptr = km.lookup.capacity();
        km.ensure(&ov);
        assert_eq!(km.lookup.capacity(), ptr);
        assert_eq!(km.lookup(&c("Ctrl+Shift+T")), Some(Action::NewTab));
    }
}
