use wake_check::PowerAction;

pub enum Screen {
    Main,
    Calendar,
    Confirm {
        action: PowerAction,
        address: String,
    },
}

impl Screen {
    pub const fn power_button_tapped(&self, x: i32, y: i32) -> bool {
        match self {
            Self::Main | Self::Calendar => {
                WAKE_BUTTON.contains(x, y) || confirmation_action(x, y).is_some()
            }
            Self::Confirm { .. } => OK_BUTTON.contains(x, y),
        }
    }

    pub fn take_confirmed(&mut self, current: &str) -> Option<(PowerAction, String)> {
        match std::mem::replace(self, Self::Main) {
            Self::Confirm { action, address } if address == current => Some((action, address)),
            _ => None,
        }
    }
}

pub const fn confirmation_action(x: i32, y: i32) -> Option<PowerAction> {
    if REBOOT_BUTTON.contains(x, y) {
        Some(PowerAction::Reboot)
    } else if SHUTDOWN_BUTTON.contains(x, y) {
        Some(PowerAction::Shutdown)
    } else {
        None
    }
}

pub const BANNER_HEIGHT: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Button {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Button {
    /// 当たり判定。右端・下端は含めない(`Rectangle::new` と同じ上限排他。
    /// `<=` にすると描画より1px広くなる)。
    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x
            && x < self.x + self.w.cast_signed()
            && y >= self.y
            && y < self.y + self.h.cast_signed()
    }
}

// メイン画面のボタン。画面下の物理ボタン帯もタッチ座標として報告される。
pub const WAKE_BUTTON: Button = Button {
    x: 10,
    y: 180,
    w: 95,
    h: 40,
};
pub const REBOOT_BUTTON: Button = Button {
    x: 112,
    ..WAKE_BUTTON
};
pub const SHUTDOWN_BUTTON: Button = Button {
    x: 214,
    ..WAKE_BUTTON
};

pub const CANCEL_BUTTON: Button = Button {
    x: 20,
    y: 116,
    w: 130,
    h: 60,
};
pub const OK_BUTTON: Button = Button {
    x: 170,
    ..CANCEL_BUTTON
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_taps_cannot_confirm_or_cancel_at_the_same_position() {
        let confirm = Screen::Confirm {
            action: PowerAction::Shutdown,
            address: "pc-a".into(),
        };
        for y in 0..240 {
            for x in 0..320 {
                if Screen::Main.power_button_tapped(x, y)
                    || Screen::Calendar.power_button_tapped(x, y)
                {
                    assert!(!confirm.power_button_tapped(x, y), "OK at ({x}, {y})");
                    assert!(!CANCEL_BUTTON.contains(x, y), "CANCEL at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn banner_never_accepts_power_taps() {
        for y in 240 - BANNER_HEIGHT.cast_signed()..240 {
            for x in 0..320 {
                assert!(
                    !Screen::Main.power_button_tapped(x, y),
                    "main at ({x}, {y})"
                );
                assert!(
                    !Screen::Calendar.power_button_tapped(x, y),
                    "calendar at ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn changed_target_discards_the_confirmation() {
        let mut screen = Screen::Confirm {
            action: PowerAction::Shutdown,
            address: "pc-a".into(),
        };
        assert_eq!(screen.take_confirmed("pc-b"), None);
        assert!(matches!(screen, Screen::Main));
        assert_eq!(screen.take_confirmed("pc-a"), None);
    }

    #[test]
    fn unchanged_target_returns_the_original_command_once() {
        for (button, action) in [
            (REBOOT_BUTTON, PowerAction::Reboot),
            (SHUTDOWN_BUTTON, PowerAction::Shutdown),
        ] {
            assert_eq!(confirmation_action(button.x, button.y), Some(action));
            let mut screen = Screen::Confirm {
                action,
                address: "pc-a".into(),
            };
            assert!(screen.power_button_tapped(OK_BUTTON.x, OK_BUTTON.y));
            assert_eq!(screen.take_confirmed("pc-a"), Some((action, "pc-a".into())));
            assert_eq!(screen.take_confirmed("pc-a"), None);
        }
    }
}
