//! Keyboard input of the nulix window: winit keys to terminal keys, and the
//! pane, tab, block and sidebar shortcuts nulix reserves.

use super::*;

/// Input modes of the focused pane, from its local model or its latest frame.
#[derive(Clone, Copy)]
pub(super) struct FocusedModes {
    pub(super) keyboard_flags: KeyboardFlags,
    pub(super) app_cursor: bool,
    pub(super) bracketed_paste: bool,
    pub(super) alternate_screen: bool,
}

#[derive(Default)]
pub(super) struct ConsumedKeyPresses(HashSet<winit::keyboard::PhysicalKey>);

impl ConsumedKeyPresses {
    pub(super) fn mark(&mut self, key: winit::keyboard::PhysicalKey) {
        self.0.insert(key);
    }

    pub(super) fn suppress_press(&self, key: winit::keyboard::PhysicalKey) -> bool {
        self.0.contains(&key)
    }

    pub(super) fn suppress_release(&mut self, key: winit::keyboard::PhysicalKey) -> bool {
        self.0.remove(&key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlockShortcut {
    Previous,
    Next,
    Select,
    CopyOutput,
    CopyInput,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PaneAction {
    SplitRight,
    SplitDown,
    Close,
    Focus(FocusDirection),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TabAction {
    New,
    Close,
    Next,
    Previous,
    Select(usize),
}

/// Ctrl+Shift+B (Cmd+Shift+B on macOS) shows or hides the up-mode sidebar.
pub(super) fn sidebar_shortcut(key: &Key, mods: KeyModifiers, macos: bool) -> bool {
    let command = if macos { mods.super_key } else { mods.control };
    matches!(key, Key::Character(text) if command && mods.shift && text.eq_ignore_ascii_case("b"))
}

pub(super) fn tab_shortcut(
    key: &Key,
    mods: KeyModifiers,
    macos: bool,
    tab_count: usize,
    active_index: usize,
) -> Option<TabAction> {
    let command = if macos { mods.super_key } else { mods.control };
    match key {
        Key::Character(text) if command && mods.shift && text.eq_ignore_ascii_case("t") => {
            Some(TabAction::New)
        }
        Key::Character(text) if command && mods.shift && text.eq_ignore_ascii_case("q") => {
            Some(TabAction::Close)
        }
        Key::Named(NamedKey::Tab) if mods.control && mods.shift => Some(TabAction::Previous),
        Key::Named(NamedKey::Tab) if mods.control => Some(TabAction::Next),
        Key::Character(text) if if macos { mods.super_key } else { mods.alt } => {
            let index = text.chars().next()?.to_digit(10)?.checked_sub(1)? as usize;
            (index < tab_count && index < 9 && index != active_index)
                .then_some(TabAction::Select(index))
        }
        _ => None,
    }
}

pub(super) fn tab_action_changes_geometry(action: TabAction) -> bool {
    matches!(action, TabAction::New | TabAction::Close)
}

pub(super) fn pane_action(key: &Key, mods: KeyModifiers, macos: bool) -> Option<PaneAction> {
    let command = if macos { mods.super_key } else { mods.control };
    let split = command && mods.shift;
    match key {
        Key::Character(text) if split && text.eq_ignore_ascii_case("d") => {
            Some(PaneAction::SplitRight)
        }
        Key::Character(text) if split && text.eq_ignore_ascii_case("e") => {
            Some(PaneAction::SplitDown)
        }
        Key::Character(text) if split && text.eq_ignore_ascii_case("w") => Some(PaneAction::Close),
        Key::Named(NamedKey::ArrowLeft) if command && mods.alt && !mods.shift => {
            Some(PaneAction::Focus(FocusDirection::Left))
        }
        Key::Named(NamedKey::ArrowRight) if command && mods.alt && !mods.shift => {
            Some(PaneAction::Focus(FocusDirection::Right))
        }
        Key::Named(NamedKey::ArrowUp) if command && mods.alt && !mods.shift => {
            Some(PaneAction::Focus(FocusDirection::Up))
        }
        Key::Named(NamedKey::ArrowDown) if command && mods.alt && !mods.shift => {
            Some(PaneAction::Focus(FocusDirection::Down))
        }
        _ => None,
    }
}

pub(super) fn key_modifiers(
    state: ModifiersState,
    caps_lock: bool,
    num_lock: bool,
) -> KeyModifiers {
    KeyModifiers {
        shift: state.contains(ModifiersState::SHIFT),
        alt: state.contains(ModifiersState::ALT),
        control: state.contains(ModifiersState::CONTROL),
        super_key: state.contains(ModifiersState::SUPER),
        caps_lock,
        num_lock,
        // winit 0.30 exposes no cross-platform hyper/meta modifier state.
        hyper: false,
        meta: false,
    }
}

pub(super) fn modifier_event_state(
    mut modifiers: KeyModifiers,
    key: TerminalKey<'_>,
    kind: KeyEventKind,
) -> KeyModifiers {
    let active = kind != KeyEventKind::Release;
    if let TerminalKey::Modifier(modifier) = key {
        match modifier {
            nulix::keyboard::ModifierKey::LeftShift | nulix::keyboard::ModifierKey::RightShift => {
                modifiers.shift = active
            }
            nulix::keyboard::ModifierKey::LeftControl
            | nulix::keyboard::ModifierKey::RightControl => modifiers.control = active,
            nulix::keyboard::ModifierKey::LeftAlt | nulix::keyboard::ModifierKey::RightAlt => {
                modifiers.alt = active
            }
            nulix::keyboard::ModifierKey::LeftSuper | nulix::keyboard::ModifierKey::RightSuper => {
                modifiers.super_key = active
            }
            nulix::keyboard::ModifierKey::CapsLock => {}
            nulix::keyboard::ModifierKey::NumLock => {}
        }
    }
    modifiers
}

pub(super) fn key_from_winit<'a>(
    key: &'a Key,
    text: Option<&'a str>,
    physical: winit::keyboard::PhysicalKey,
    kitty_active: bool,
) -> Option<KeyInput<'a>> {
    use nulix::keyboard::ModifierKey;
    use winit::keyboard::KeyCode;

    let physical_numpad = match physical {
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad0) => Some(0),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad1) => Some(1),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad2) => Some(2),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad3) => Some(3),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad4) => Some(4),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad5) => Some(5),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad6) => Some(6),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad7) => Some(7),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad8) => Some(8),
        winit::keyboard::PhysicalKey::Code(KeyCode::Numpad9) => Some(9),
        _ => None,
    };
    if kitty_active && !matches!(key, Key::Character(_)) {
        let keypad_navigation = match (physical, key) {
            (
                winit::keyboard::PhysicalKey::Code(KeyCode::Numpad0),
                Key::Named(NamedKey::Insert),
            ) => Some(nulix::keyboard::KeypadKey::Insert),
            (winit::keyboard::PhysicalKey::Code(KeyCode::Numpad1), Key::Named(NamedKey::End)) => {
                Some(nulix::keyboard::KeypadKey::End)
            }
            (
                winit::keyboard::PhysicalKey::Code(KeyCode::Numpad2),
                Key::Named(NamedKey::ArrowDown),
            ) => Some(nulix::keyboard::KeypadKey::Down),
            (
                winit::keyboard::PhysicalKey::Code(KeyCode::Numpad3),
                Key::Named(NamedKey::PageDown),
            ) => Some(nulix::keyboard::KeypadKey::PageDown),
            (
                winit::keyboard::PhysicalKey::Code(KeyCode::Numpad4),
                Key::Named(NamedKey::ArrowLeft),
            ) => Some(nulix::keyboard::KeypadKey::Left),
            (winit::keyboard::PhysicalKey::Code(KeyCode::Numpad5), Key::Named(NamedKey::Clear)) => {
                Some(nulix::keyboard::KeypadKey::Begin)
            }
            (
                winit::keyboard::PhysicalKey::Code(KeyCode::Numpad6),
                Key::Named(NamedKey::ArrowRight),
            ) => Some(nulix::keyboard::KeypadKey::Right),
            (winit::keyboard::PhysicalKey::Code(KeyCode::Numpad7), Key::Named(NamedKey::Home)) => {
                Some(nulix::keyboard::KeypadKey::Home)
            }
            (
                winit::keyboard::PhysicalKey::Code(KeyCode::Numpad8),
                Key::Named(NamedKey::ArrowUp),
            ) => Some(nulix::keyboard::KeypadKey::Up),
            (
                winit::keyboard::PhysicalKey::Code(KeyCode::Numpad9),
                Key::Named(NamedKey::PageUp),
            ) => Some(nulix::keyboard::KeypadKey::PageUp),
            (
                winit::keyboard::PhysicalKey::Code(KeyCode::NumpadDecimal),
                Key::Named(NamedKey::Delete),
            ) => Some(nulix::keyboard::KeypadKey::Delete),
            _ => None,
        };
        if let Some(key) = keypad_navigation {
            return Some(KeyInput::new(TerminalKey::NumpadKey(key)));
        }
        if let Some(number) = physical_numpad {
            return Some(KeyInput::new(TerminalKey::Numpad(number)));
        }
        if physical == winit::keyboard::PhysicalKey::Code(KeyCode::NumpadEnter) {
            return Some(KeyInput::new(TerminalKey::NumpadEnter));
        }
        let keypad = match physical {
            winit::keyboard::PhysicalKey::Code(KeyCode::NumpadDecimal) => {
                Some(nulix::keyboard::KeypadKey::Decimal)
            }
            winit::keyboard::PhysicalKey::Code(KeyCode::NumpadDivide) => {
                Some(nulix::keyboard::KeypadKey::Divide)
            }
            winit::keyboard::PhysicalKey::Code(KeyCode::NumpadMultiply) => {
                Some(nulix::keyboard::KeypadKey::Multiply)
            }
            winit::keyboard::PhysicalKey::Code(KeyCode::NumpadSubtract) => {
                Some(nulix::keyboard::KeypadKey::Subtract)
            }
            winit::keyboard::PhysicalKey::Code(KeyCode::NumpadAdd) => {
                Some(nulix::keyboard::KeypadKey::Add)
            }
            winit::keyboard::PhysicalKey::Code(KeyCode::NumpadEqual) => {
                Some(nulix::keyboard::KeypadKey::Equal)
            }
            winit::keyboard::PhysicalKey::Code(KeyCode::NumpadComma) => {
                Some(nulix::keyboard::KeypadKey::Separator)
            }
            _ => None,
        };
        if let Some(keypad) = keypad {
            return Some(KeyInput::new(TerminalKey::NumpadKey(keypad)));
        }
    }

    let terminal_key = match key {
        Key::Named(NamedKey::Enter) => TerminalKey::Enter,
        Key::Named(NamedKey::Tab) => TerminalKey::Tab,
        Key::Named(NamedKey::Backspace) => TerminalKey::Backspace,
        Key::Named(NamedKey::Escape) => TerminalKey::Escape,
        Key::Named(NamedKey::ArrowUp) => TerminalKey::Up,
        Key::Named(NamedKey::ArrowDown) => TerminalKey::Down,
        Key::Named(NamedKey::ArrowLeft) => TerminalKey::Left,
        Key::Named(NamedKey::ArrowRight) => TerminalKey::Right,
        Key::Named(NamedKey::Home) => TerminalKey::Home,
        Key::Named(NamedKey::End) => TerminalKey::End,
        Key::Named(NamedKey::PageUp) => TerminalKey::PageUp,
        Key::Named(NamedKey::PageDown) => TerminalKey::PageDown,
        Key::Named(NamedKey::Insert) => TerminalKey::Insert,
        Key::Named(NamedKey::Delete) => TerminalKey::Delete,
        Key::Named(NamedKey::F1) => TerminalKey::Function(1),
        Key::Named(NamedKey::F2) => TerminalKey::Function(2),
        Key::Named(NamedKey::F3) => TerminalKey::Function(3),
        Key::Named(NamedKey::F4) => TerminalKey::Function(4),
        Key::Named(NamedKey::F5) => TerminalKey::Function(5),
        Key::Named(NamedKey::F6) => TerminalKey::Function(6),
        Key::Named(NamedKey::F7) => TerminalKey::Function(7),
        Key::Named(NamedKey::F8) => TerminalKey::Function(8),
        Key::Named(NamedKey::F9) => TerminalKey::Function(9),
        Key::Named(NamedKey::F10) => TerminalKey::Function(10),
        Key::Named(NamedKey::F11) => TerminalKey::Function(11),
        Key::Named(NamedKey::F12) => TerminalKey::Function(12),
        Key::Named(NamedKey::Shift) => TerminalKey::Modifier(match physical {
            winit::keyboard::PhysicalKey::Code(KeyCode::ShiftRight) => ModifierKey::RightShift,
            _ => ModifierKey::LeftShift,
        }),
        Key::Named(NamedKey::Control) => TerminalKey::Modifier(match physical {
            winit::keyboard::PhysicalKey::Code(KeyCode::ControlRight) => ModifierKey::RightControl,
            _ => ModifierKey::LeftControl,
        }),
        Key::Named(NamedKey::Alt) => TerminalKey::Modifier(match physical {
            winit::keyboard::PhysicalKey::Code(KeyCode::AltRight) => ModifierKey::RightAlt,
            _ => ModifierKey::LeftAlt,
        }),
        Key::Named(NamedKey::Super) => TerminalKey::Modifier(match physical {
            winit::keyboard::PhysicalKey::Code(KeyCode::SuperRight) => ModifierKey::RightSuper,
            _ => ModifierKey::LeftSuper,
        }),
        Key::Named(NamedKey::CapsLock) => TerminalKey::Modifier(ModifierKey::CapsLock),
        Key::Named(NamedKey::NumLock) => TerminalKey::Modifier(ModifierKey::NumLock),
        Key::Named(NamedKey::Space) => TerminalKey::Text(text.unwrap_or(" ")),
        Key::Character(character) => TerminalKey::Text(
            text.filter(|value| !value.is_empty())
                .unwrap_or(character.as_str()),
        ),
        _ => TerminalKey::Text(text.filter(|value| !value.is_empty())?),
    };
    let mut input = KeyInput::new(terminal_key);
    input.associated_text = text;
    if matches!(terminal_key, TerminalKey::Text(_)) {
        input.shifted_key_code = text.and_then(|value| value.chars().next()).map(u32::from);
        let base = physical_ascii_key(physical);
        input.base_layout_key_code = base;
        input.key_code = match terminal_key {
            TerminalKey::Text(value) => value.chars().next().map(|character| {
                if character.is_alphabetic() {
                    character.to_lowercase().next().unwrap_or(character) as u32
                } else {
                    base.unwrap_or(character as u32)
                }
            }),
            _ => None,
        };
        if matches!(key, Key::Named(NamedKey::Space)) {
            input.key_code = Some(32);
        }
    }
    Some(input)
}

pub(super) fn physical_ascii_key(physical: winit::keyboard::PhysicalKey) -> Option<u32> {
    use winit::keyboard::{KeyCode, PhysicalKey};
    let value = match physical {
        PhysicalKey::Code(KeyCode::KeyA) => 'a',
        PhysicalKey::Code(KeyCode::KeyB) => 'b',
        PhysicalKey::Code(KeyCode::KeyC) => 'c',
        PhysicalKey::Code(KeyCode::KeyD) => 'd',
        PhysicalKey::Code(KeyCode::KeyE) => 'e',
        PhysicalKey::Code(KeyCode::KeyF) => 'f',
        PhysicalKey::Code(KeyCode::KeyG) => 'g',
        PhysicalKey::Code(KeyCode::KeyH) => 'h',
        PhysicalKey::Code(KeyCode::KeyI) => 'i',
        PhysicalKey::Code(KeyCode::KeyJ) => 'j',
        PhysicalKey::Code(KeyCode::KeyK) => 'k',
        PhysicalKey::Code(KeyCode::KeyL) => 'l',
        PhysicalKey::Code(KeyCode::KeyM) => 'm',
        PhysicalKey::Code(KeyCode::KeyN) => 'n',
        PhysicalKey::Code(KeyCode::KeyO) => 'o',
        PhysicalKey::Code(KeyCode::KeyP) => 'p',
        PhysicalKey::Code(KeyCode::KeyQ) => 'q',
        PhysicalKey::Code(KeyCode::KeyR) => 'r',
        PhysicalKey::Code(KeyCode::KeyS) => 's',
        PhysicalKey::Code(KeyCode::KeyT) => 't',
        PhysicalKey::Code(KeyCode::KeyU) => 'u',
        PhysicalKey::Code(KeyCode::KeyV) => 'v',
        PhysicalKey::Code(KeyCode::KeyW) => 'w',
        PhysicalKey::Code(KeyCode::KeyX) => 'x',
        PhysicalKey::Code(KeyCode::KeyY) => 'y',
        PhysicalKey::Code(KeyCode::KeyZ) => 'z',
        PhysicalKey::Code(KeyCode::Digit0) => '0',
        PhysicalKey::Code(KeyCode::Digit1) => '1',
        PhysicalKey::Code(KeyCode::Digit2) => '2',
        PhysicalKey::Code(KeyCode::Digit3) => '3',
        PhysicalKey::Code(KeyCode::Digit4) => '4',
        PhysicalKey::Code(KeyCode::Digit5) => '5',
        PhysicalKey::Code(KeyCode::Digit6) => '6',
        PhysicalKey::Code(KeyCode::Digit7) => '7',
        PhysicalKey::Code(KeyCode::Digit8) => '8',
        PhysicalKey::Code(KeyCode::Digit9) => '9',
        PhysicalKey::Code(KeyCode::Equal) => '=',
        PhysicalKey::Code(KeyCode::Minus) => '-',
        PhysicalKey::Code(KeyCode::BracketLeft) => '[',
        PhysicalKey::Code(KeyCode::BracketRight) => ']',
        PhysicalKey::Code(KeyCode::Backslash) => '\\',
        PhysicalKey::Code(KeyCode::Semicolon) => ';',
        PhysicalKey::Code(KeyCode::Quote) => '\'',
        PhysicalKey::Code(KeyCode::Comma) => ',',
        PhysicalKey::Code(KeyCode::Period) => '.',
        PhysicalKey::Code(KeyCode::Slash) => '/',
        PhysicalKey::Code(KeyCode::Backquote) => '`',
        _ => return None,
    };
    Some(value as u32)
}

pub(super) fn block_shortcut(key: &Key, mods: KeyModifiers, macos: bool) -> Option<BlockShortcut> {
    let control_shift = mods.control && mods.shift;
    match key {
        Key::Named(NamedKey::ArrowUp)
            if (mods.control && mods.shift) || (macos && mods.super_key && !mods.shift) =>
        {
            Some(BlockShortcut::Previous)
        }
        Key::Named(NamedKey::ArrowDown)
            if (mods.control && mods.shift) || (macos && mods.super_key && !mods.shift) =>
        {
            Some(BlockShortcut::Next)
        }
        Key::Character(text)
            if (control_shift || (macos && mods.super_key && mods.shift))
                && text.eq_ignore_ascii_case("a") =>
        {
            Some(BlockShortcut::Select)
        }
        Key::Character(text) if control_shift && text.eq_ignore_ascii_case("o") => {
            Some(BlockShortcut::CopyOutput)
        }
        Key::Character(text) if control_shift && text.eq_ignore_ascii_case("l") => {
            Some(BlockShortcut::CopyInput)
        }
        _ => None,
    }
}

pub(super) fn route_block_shortcut(
    shortcut: Option<BlockShortcut>,
    alternate_screen_active: bool,
) -> Option<BlockShortcut> {
    (!alternate_screen_active).then_some(shortcut).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nulix::keyboard::Modifiers;

    #[test]
    fn tab_shortcuts_route_new_close_cycle_and_numbered_selection() {
        let control_shift = Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        };
        let control = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };
        assert_eq!(
            tab_shortcut(&Key::Character("t".into()), control_shift, false, 2, 0),
            Some(TabAction::New)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("q".into()), control_shift, false, 2, 0),
            Some(TabAction::Close)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::Tab), control, false, 2, 0),
            Some(TabAction::Next)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::Tab), control_shift, false, 2, 0),
            Some(TabAction::Previous)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("2".into()), alt, false, 3, 0),
            Some(TabAction::Select(1))
        );
        assert_eq!(
            tab_shortcut(&Key::Character("2".into()), alt, false, 3, 1),
            None,
            "Alt+2 must reach the shell when tab 2 is already active"
        );
        assert_eq!(
            tab_shortcut(&Key::Character("9".into()), alt, false, 2, 0),
            None
        );
        assert_eq!(
            tab_shortcut(&Key::Character("1".into()), alt, false, 1, 0),
            None,
            "Alt+1 must reach the shell when it would select the current tab"
        );
        assert_eq!(
            tab_shortcut(
                &Key::Character("2".into()),
                Modifiers {
                    super_key: true,
                    ..alt
                },
                true,
                3,
                0
            ),
            Some(TabAction::Select(1))
        );
    }

    #[test]
    fn winit_key_input_keeps_unshifted_and_physical_alternate_codes() {
        let logical = Key::Character("A".into());
        let input = key_from_winit(
            &logical,
            Some("A"),
            winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyA),
            true,
        )
        .unwrap();
        assert_eq!(input.key_code, Some(u32::from('a')));
        assert_eq!(input.shifted_key_code, Some(u32::from('A')));
        assert_eq!(input.base_layout_key_code, Some(u32::from('a')));

        let logical = Key::Character("Ф".into());
        let input = key_from_winit(
            &logical,
            Some("Ф"),
            winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyA),
            true,
        )
        .unwrap();
        assert_eq!(input.key_code, Some(u32::from('ф')));
        assert_eq!(input.base_layout_key_code, Some(u32::from('a')));
    }

    #[test]
    fn named_text_keys_keep_legacy_and_kitty_text() {
        let physical = winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Space);
        let encode = |input, flags| {
            encode_key_with_flags(
                input,
                Modifiers::default(),
                false,
                flags,
                KeyEventKind::Press,
            )
            .unwrap()
        };
        let space = Key::Named(NamedKey::Space);
        let legacy = key_from_winit(&space, Some(" "), physical, false).unwrap();
        assert_eq!(encode(legacy, KeyboardFlags::empty()), b" ");

        let kitty = key_from_winit(&space, Some(" "), physical, true).unwrap();
        assert_eq!(kitty.key_code, Some(32));
        assert_eq!(encode(kitty, KeyboardFlags::DISAMBIGUATE), b" ");
        assert_eq!(encode(kitty, KeyboardFlags::REPORT_ALL), b"\x1b[32u");

        let unmapped = Key::Named(NamedKey::Help);
        let input = key_from_winit(
            &unmapped,
            Some("z"),
            winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyZ),
            true,
        )
        .unwrap();
        assert_eq!(input.key, TerminalKey::Text("z"));
        assert_eq!(encode(input, KeyboardFlags::REPORT_ALL), b"\x1b[122u");
    }

    #[test]
    fn keypad_navigation_uses_keypad_codes_only_for_non_text_kitty_events() {
        let logical = Key::Character("4".into());
        let legacy = key_from_winit(
            &logical,
            Some("4"),
            winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Numpad4),
            false,
        )
        .unwrap();
        assert_eq!(legacy.key, TerminalKey::Text("4"));

        let navigation = Key::Named(NamedKey::Home);
        let kitty = key_from_winit(
            &navigation,
            None,
            winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Numpad7),
            true,
        )
        .unwrap();
        assert_eq!(
            kitty.key,
            TerminalKey::NumpadKey(nulix::keyboard::KeypadKey::Home)
        );
    }

    #[test]
    fn numpad_navigation_does_not_become_a_digit_when_numlock_is_off() {
        let physical = winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Numpad7);
        let home = Key::Named(NamedKey::Home);
        let legacy = key_from_winit(&home, None, physical, false).unwrap();
        assert_eq!(legacy.key, TerminalKey::Home);
        let kitty = key_from_winit(&home, None, physical, true).unwrap();
        assert_eq!(
            kitty.key,
            TerminalKey::NumpadKey(nulix::keyboard::KeypadKey::Home)
        );
    }

    #[test]
    fn consumed_shortcut_press_suppresses_repeat_and_release() {
        let key = winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::KeyC);
        let mut consumed = ConsumedKeyPresses::default();
        consumed.mark(key);
        assert!(consumed.suppress_press(key));
        assert!(consumed.suppress_press(key), "repeat remains consumed");
        assert!(consumed.suppress_release(key));
        assert!(!consumed.suppress_press(key));
        assert!(!consumed.suppress_release(key));
    }

    #[test]
    fn modifier_key_event_state_includes_press_and_release_effect() {
        let modifiers = Modifiers::default();
        let pressed = modifier_event_state(
            modifiers,
            TerminalKey::Modifier(nulix::keyboard::ModifierKey::LeftControl),
            KeyEventKind::Press,
        );
        assert!(pressed.control);
        let released = modifier_event_state(
            pressed,
            TerminalKey::Modifier(nulix::keyboard::ModifierKey::LeftControl),
            KeyEventKind::Release,
        );
        assert!(!released.control);
    }

    #[test]
    fn sidebar_shortcut_is_ctrl_shift_b_or_cmd_shift_b() {
        let control_shift = Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        };
        let super_shift = Modifiers {
            super_key: true,
            shift: true,
            ..Modifiers::default()
        };
        let b = Key::Character("B".into());
        assert!(super::sidebar_shortcut(&b, control_shift, false));
        assert!(super::sidebar_shortcut(&b, super_shift, true));
        assert!(!super::sidebar_shortcut(&b, control_shift, true));
        assert!(!super::sidebar_shortcut(
            &Key::Character("t".into()),
            control_shift,
            false
        ));
    }

    #[test]
    fn pane_shortcuts_are_distinct_from_terminal_and_block_navigation_keys() {
        let control_shift = Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        };
        let control_alt = Modifiers {
            control: true,
            alt: true,
            ..Modifiers::default()
        };
        assert_eq!(
            pane_action(&Key::Character("d".into()), control_shift, false),
            Some(PaneAction::SplitRight)
        );
        assert_eq!(
            pane_action(&Key::Character("e".into()), control_shift, false),
            Some(PaneAction::SplitDown)
        );
        assert_eq!(
            pane_action(&Key::Character("w".into()), control_shift, false),
            Some(PaneAction::Close)
        );
        assert_eq!(
            pane_action(&Key::Named(NamedKey::ArrowLeft), control_alt, false),
            Some(PaneAction::Focus(nulix::layout::FocusDirection::Left))
        );
        assert_eq!(
            pane_action(&Key::Named(NamedKey::ArrowUp), control_shift, false),
            None
        );

        let command_shift = Modifiers {
            super_key: true,
            shift: true,
            ..Modifiers::default()
        };
        let command_alt = Modifiers {
            super_key: true,
            alt: true,
            ..Modifiers::default()
        };
        assert_eq!(
            pane_action(&Key::Character("D".into()), command_shift, true),
            Some(PaneAction::SplitRight)
        );
        assert_eq!(
            pane_action(&Key::Character("W".into()), command_shift, true),
            Some(PaneAction::Close)
        );
        assert_eq!(
            pane_action(&Key::Named(NamedKey::ArrowDown), command_alt, true),
            Some(PaneAction::Focus(nulix::layout::FocusDirection::Down))
        );
    }

    #[test]
    fn block_shortcuts_are_distinct_from_copy_and_paste() {
        let control_shift = Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            block_shortcut(&Key::Named(NamedKey::ArrowUp), control_shift, false),
            Some(BlockShortcut::Previous)
        );
        assert_eq!(
            block_shortcut(&Key::Named(NamedKey::ArrowDown), control_shift, false),
            Some(BlockShortcut::Next)
        );
        assert_eq!(
            block_shortcut(&Key::Character("a".into()), control_shift, false),
            Some(BlockShortcut::Select)
        );
        assert_eq!(
            block_shortcut(&Key::Character("o".into()), control_shift, false),
            Some(BlockShortcut::CopyOutput)
        );
        assert_eq!(
            block_shortcut(&Key::Character("l".into()), control_shift, false),
            Some(BlockShortcut::CopyInput)
        );
        assert_eq!(
            block_shortcut(&Key::Character("c".into()), control_shift, false),
            None
        );
        assert_eq!(
            block_shortcut(&Key::Character("v".into()), control_shift, false),
            None
        );
        let command_shift = Modifiers {
            super_key: true,
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            block_shortcut(&Key::Character("a".into()), command_shift, true),
            Some(BlockShortcut::Select)
        );
        let command = Modifiers {
            super_key: true,
            ..Modifiers::default()
        };
        assert_eq!(
            block_shortcut(&Key::Named(NamedKey::ArrowUp), command, true),
            Some(BlockShortcut::Previous)
        );
        assert_eq!(
            block_shortcut(&Key::Named(NamedKey::ArrowDown), command, true),
            Some(BlockShortcut::Next)
        );
        assert_eq!(
            block_shortcut(&Key::Character("o".into()), command_shift, true),
            None
        );
    }

    #[test]
    fn block_shortcuts_are_routed_to_the_application_in_alternate_screen() {
        assert_eq!(
            route_block_shortcut(Some(BlockShortcut::Previous), true),
            None
        );
        assert_eq!(
            route_block_shortcut(Some(BlockShortcut::Previous), false),
            Some(BlockShortcut::Previous)
        );
        assert_eq!(route_block_shortcut(None, true), None);
    }

    #[test]
    fn tab_switch_actions_do_not_request_pty_or_model_resize() {
        assert!(!tab_action_changes_geometry(TabAction::Next));
        assert!(!tab_action_changes_geometry(TabAction::Previous));
        assert!(!tab_action_changes_geometry(TabAction::Select(1)));
        assert!(tab_action_changes_geometry(TabAction::New));
        assert!(tab_action_changes_geometry(TabAction::Close));
    }
}
