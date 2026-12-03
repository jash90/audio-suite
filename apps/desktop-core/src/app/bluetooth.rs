//! The "Disconnect idle Bluetooth headphones" setting: toggle and timeout,
//! the listener behind them (an [`Engine`] call) and the status line.

use crate::bt_idle::status_line;
use crate::engine::Engine;
use crate::model::BluetoothIdleView;
use crate::settings::{SettingsStore, BT_IDLE_MINUTES_RANGE};

use super::{AppCore, CommandResult, LoginItem};

impl<E: Engine, S: SettingsStore, L: LoginItem> AppCore<E, S, L> {
    /// Turns the listener on or off and sets its idle timeout (minutes).
    /// The choice is saved; a start that fails leaves it off and says why.
    pub fn set_bt_idle(&mut self, enabled: bool, minutes: f64) -> CommandResult {
        if !BT_IDLE_MINUTES_RANGE.contains(&minutes) {
            return Err(format!(
                "The idle time must be from {} to {} minutes.",
                BT_IDLE_MINUTES_RANGE.start(),
                BT_IDLE_MINUTES_RANGE.end()
            ));
        }
        let started = if enabled {
            self.engine.bt_idle_start(minutes)
        } else {
            self.engine.bt_idle_stop();
            Ok(())
        };
        self.bt_idle_error = None;
        self.settings.bt_idle_minutes = minutes;
        self.settings.bt_idle_enabled = enabled && started.is_ok();
        self.save();
        started?;
        Ok(self.state())
    }

    /// At launch: starts the listener when the setting was left on.
    pub fn resume_bt_idle(&mut self) {
        if self.settings.bt_idle_enabled {
            self.bt_idle_error = self.engine.bt_idle_start(self.settings.bt_idle_minutes).err();
        }
    }

    pub(super) fn bt_idle_view(&mut self) -> BluetoothIdleView {
        let supported = self.engine.bt_idle_supported();
        let enabled = self.settings.bt_idle_enabled;
        let mut report = self.engine.bt_idle_report();
        if report.error.is_none() {
            report.error = self.bt_idle_error.clone();
        }
        BluetoothIdleView {
            supported,
            enabled,
            minutes: self.settings.bt_idle_minutes,
            status: status_line(supported, enabled, &report),
            error: report.error.filter(|_| enabled),
        }
    }

    /// Whether the listener exists on this system (else no menu line).
    pub fn bt_idle_supported(&self) -> bool {
        self.engine.bt_idle_supported()
    }

    /// The tray menu's status line (cheap: no settings write, no snapshot).
    pub fn bt_idle_menu_line(&mut self) -> String {
        self.bt_idle_view().status
    }
}
