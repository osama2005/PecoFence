//! Temporary presentation visibility. This is not a capture or screen-sharing control.

use super::*;
use std::cell::Cell;

thread_local! {
    // All fence HWNDs and the desktop anchor are confined to this UI thread. Keeping
    // the override here also gates native show requests that re-enter a fence handler.
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn active() -> bool {
    ACTIVE.with(Cell::get)
}

pub(super) const SHORTCUT: &str = "Ctrl+Alt+Shift+F11";

pub(super) struct Presentation {
    desktop: Option<String>,
    visible: HashMap<FenceId, bool>,
}

impl App {
    /// A fixed shortcut with a tray/settings fallback if another program owns it.
    pub(super) fn sync_presentation_hotkey(&mut self) {
        let hwnd = self.control.hwnd();
        if self.hotkeys_paused {
            if std::mem::take(&mut self.presentation_hotkey) {
                hotkey::unregister(hwnd, HOTKEY_PRESENTATION);
            }
        } else if !self.presentation_hotkey {
            const VK_F11: u32 = 0x7A;
            self.presentation_hotkey = hotkey::register(
                hwnd,
                HOTKEY_PRESENTATION,
                hotkey::mods::CONTROL | hotkey::mods::ALT | hotkey::mods::SHIFT | hotkey::mods::NOREPEAT,
                VK_F11,
            );
        }
    }

    pub(super) fn toggle_presentation(&mut self) {
        if let Some(before) = self.presentation.take() {
            ACTIVE.with(|mode| mode.set(false));
            let same_desktop = before.desktop == self.state.current_desktop;
            for (id, w) in &self.fences {
                // Fences already hidden before Presentation stay hidden. New windows and
                // windows on a different virtual desktop resume their current normal policy.
                let was_hidden = same_desktop && before.visible.get(id) == Some(&false);
                let held = self.anchor.borrow().as_ref().is_some_and(|a| {
                    a.quick_hides(w.hwnd(), self.windows_desktop)
                });
                if !was_hidden && !held {
                    w.show(false);
                }
            }
            if let Some(anchor) = self.anchor.borrow_mut().as_mut() {
                anchor.reanchor("presentation ended");
            }
            tracing::info!(fences = self.fences.len(), "presentation ended");
        } else {
            if self.windows_desktop {
                self.settings_error(pecofence_core::i18n::text("请先退出临时 Windows 桌面。"));
                return;
            }
            self.end_peek_now();
            pecofence_platform::local_preview::dismiss();
            // Don't leave the separate rename box floating over the hidden panels.
            if crate::rename::active_target().is_some() {
                crate::rename::end_active(false);
            }
            let visible = self.fences.iter()
                .filter_map(|(id, w)| w.visibility_before_presentation().map(|shown| (*id, shown)))
                .collect();
            self.presentation = Some(Presentation {
                desktop: self.state.current_desktop.clone(),
                visible,
            });
            ACTIVE.with(|mode| mode.set(true));
            for w in self.fences.values().chain(self.dying.iter()) {
                w.hide_for_presentation();
            }
            tracing::info!(fences = self.fences.len(), "presentation started");
        }
        self.push_settings_state();
    }
}
