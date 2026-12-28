//! Windows Terminal key and mouse feel. While the terminal has focus, plain Ctrl
//! chords belong to the remote program; its own shortcuts all carry Shift or Alt.
use gpui_kit::{App, Keystroke, Modifiers};

const CTRL: Modifiers = Modifiers { control: true, alt: false, shift: false, platform: false, function: false };

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<super::KeyboardPreferences>().is_some_and(|prefs| prefs.windows_keys)
}

/// Ctrl+letter and the other C0 chords that readline and agent CLIs bind.
pub fn is_control_chord(key: &Keystroke) -> bool {
    key.modifiers == CTRL
        && (matches!(key.key.as_str(), "[" | "\\" | "]" | "^" | "_" | "@" | "/" | "space")
            || matches!(key.key.as_bytes(), [byte] if byte.is_ascii_alphabetic()))
}

/// The chord must reach the terminal instead of an application shortcut.
pub fn passes_to_terminal(key: &Keystroke, cx: &App) -> bool {
    is_control_chord(key) && enabled(cx)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Paste,
    Copy,
    Search,
}

/// Without a selection Ctrl+C stays an interrupt.
pub fn action(key: &Keystroke, has_selection: bool) -> Option<Action> {
    let is = |name: &str| key.key.eq_ignore_ascii_case(name);
    if key.modifiers == CTRL {
        if is("v") {
            return Some(Action::Paste);
        }
        return (is("c") && has_selection).then_some(Action::Copy);
    }
    (is("f") && key.modifiers == Modifiers { shift: true, ..CTRL }).then_some(Action::Search)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_control_chords_belong_to_the_remote_program() {
        for chord in ["ctrl-w", "ctrl-j", "ctrl-k", "ctrl-b", "ctrl-[", "ctrl-\\", "ctrl-]", "ctrl-/", "ctrl-space"] {
            assert!(is_control_chord(&Keystroke::parse(chord).unwrap()), "{chord}");
        }
        for chord in ["ctrl-shift-w", "ctrl-alt-w", "alt-m", "w", "ctrl-tab", "ctrl-1", "ctrl-,", "ctrl-=", "ctrl-f5"] {
            assert!(!is_control_chord(&Keystroke::parse(chord).unwrap()), "{chord}");
        }
    }

    #[test]
    fn clipboard_chords_keep_the_interrupt_without_a_selection() {
        let of = |chord: &'static str, selected| action(&Keystroke::parse(chord).unwrap(), selected);
        assert_eq!(of("ctrl-v", false), Some(Action::Paste));
        assert_eq!(of("ctrl-c", true), Some(Action::Copy));
        assert_eq!(of("ctrl-c", false), None);
        assert_eq!(of("ctrl-shift-f", false), Some(Action::Search));
        assert_eq!(of("ctrl-alt-v", true), None);
    }
}
