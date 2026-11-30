//! `Processor` side of workspace save / restore (`workspace::session_store`): collect every
//! window's snapshot and write it off the UI thread, restore saved windows at launch or on
//! demand, and autosave debounced after structural changes.

use std::collections::HashSet;
use std::error::Error;

use log::error;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use crate::cli::WindowOptions;
use crate::workspace::session_store::{self as store, RestoreReport, WindowSnapshot};

use super::{Event, EventType, Processor};

impl Processor {
    /// Handle save/restore events; any other event is handed back (and arms the autosave
    /// when it changes the window/tab structure).
    pub(super) fn session_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        payload: EventType,
        window_id: Option<WindowId>,
    ) -> Option<(EventType, Option<WindowId>)> {
        match payload {
            EventType::SaveWorkspace { reply_to } => {
                if self.windows.values().any(|w| !w.workspace.tabs.is_empty()) {
                    let snap = store::collect(self.windows.iter(), reply_to);
                    store::write_async(snap, reply_to, self.proxy.clone());
                }
            },
            EventType::RestoreWorkspace { from, plan: None } => {
                store::load_async(from, self.proxy.clone());
            },
            EventType::RestoreWorkspace { from, plan: Some(plan) } => {
                let open = store::open_sessions(self.windows.values().map(|w| &w.workspace));
                let report = self.restore_windows(event_loop, &plan.windows, &open, true);
                let msg = if report.windows == 0 {
                    Some("Nothing to restore: saved threads are already open".to_string())
                } else {
                    report.message(true)
                };
                self.toast(from, msg);
            },
            EventType::UpdateStatus => {
                for win in self.windows.values_mut() {
                    win.dirty = true;
                    if win.display.window.has_frame {
                        win.display.window.request_redraw();
                    }
                }
            },
            EventType::ApplyUpdate => {
                if crate::updater::request_restart() {
                    // Save synchronously: the relaunched jcode+ restores this workspace.
                    if self.windows.values().any(|w| !w.workspace.tabs.is_empty()) {
                        let snap = store::collect(self.windows.iter(), None);
                        if let Some(path) = store::file_path() {
                            if let Err(err) = store::write_atomic(&path, &snap) {
                                error!("workspace save before update failed: {err}");
                            }
                        }
                    }
                    event_loop.exit();
                }
            },
            EventType::WorkspaceToast(msg) => {
                let id = window_id?;
                let win = self.windows.get_mut(&id)?;
                let show = msg.is_some();
                win.workspace.save_ui.set_toast(msg);
                win.dirty = true;
                if win.display.window.has_frame {
                    win.display.window.request_redraw();
                }
                if show {
                    store::schedule_toast_clear(&mut self.scheduler, id);
                }
            },
            other => {
                if store::is_structural(&other) {
                    store::schedule_autosave(&mut self.scheduler);
                }
                return Some((other, window_id));
            },
        }
        None
    }

    fn toast(&self, win: WindowId, msg: Option<String>) {
        if let Some(msg) = msg {
            let _ = self.proxy.send_event(Event::new(EventType::WorkspaceToast(Some(msg)), win));
        }
    }

    /// Launch: recreate the saved windows instead of one fresh window. `None` when there is
    /// nothing to restore, restore is off, or the command line opens something explicit.
    pub(super) fn restore_at_launch(
        &mut self,
        event_loop: &ActiveEventLoop,
        options: &WindowOptions,
    ) -> Option<Result<(), Box<dyn Error>>> {
        let preload = self.restore_preload.take()?;
        if store::explicit_launch(options) {
            return None;
        }
        let plan = preload.join().ok()??;
        let (first, rest) = plan.windows.split_first()?;
        store::stash_initial(Some((first.clone(), HashSet::new())));
        let res = self.create_initial_window(event_loop, options.clone());
        store::stash_initial(None);
        if let Err(err) = res {
            return Some(Err(err));
        }
        let mut report = store::take_initial_report();
        let first_id = self.windows.keys().next().copied();
        if let Some(ctx) = first_id.and_then(|id| self.windows.get(&id)) {
            store::apply_geometry(&ctx.display.window, first, event_loop);
        }
        report.add(&self.restore_windows(event_loop, rest, &HashSet::new(), false));
        if let Some(id) = first_id {
            self.toast(id, report.message(false));
        }
        Some(Ok(()))
    }

    /// Open saved windows. A window whose jcode threads are all open already is skipped; at
    /// runtime (`resumable_only`) so is one with no saved thread to resume (it would only
    /// duplicate fresh panes).
    fn restore_windows(
        &mut self,
        event_loop: &ActiveEventLoop,
        windows: &[WindowSnapshot],
        skip: &HashSet<String>,
        resumable_only: bool,
    ) -> RestoreReport {
        let mut report = RestoreReport::default();
        for win in windows.iter().filter(|w| !w.tabs.is_empty()) {
            let (new, skipped) = store::pending_panes(win, skip);
            let nothing_to_resume = resumable_only && store::resumable_panes(win, skip) == 0;
            if (new == 0 && skipped > 0) || nothing_to_resume {
                report.skipped += skipped;
                continue;
            }
            match self.create_restored_window(event_loop, win, skip) {
                Some(r) => report.add(&r),
                None => error!("workspace restore: could not open a saved window"),
            }
        }
        if report.windows > 0 {
            store::schedule_autosave(&mut self.scheduler);
        }
        report
    }

    fn create_restored_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        win: &WindowSnapshot,
        skip: &HashSet<String>,
    ) -> Option<RestoreReport> {
        for window_context in self.windows.values_mut() {
            window_context.display.make_not_current();
        }
        let before: HashSet<WindowId> = self.windows.keys().copied().collect();
        store::stash_initial(Some((win.clone(), skip.clone())));
        let res = self.create_window(event_loop, WindowOptions::default());
        store::stash_initial(None);
        if let Err(err) = res {
            error!("workspace restore: {err:?}");
            return None;
        }
        let report = store::take_initial_report();
        let id = self.windows.keys().find(|id| !before.contains(id)).copied()?;
        store::apply_geometry(&self.windows[&id].display.window, win, event_loop);
        Some(report)
    }
}
