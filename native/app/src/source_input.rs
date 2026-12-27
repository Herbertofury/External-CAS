//! Native desktop keyboard facts forwarded to the original movie. Text
//! controls follow the pinned Ruffle desktop host's editing semantics.
use eframe::egui;
use external_cas_source_ui::{
    ImeEvent, KeyDescriptor, KeyLocation, LogicalKey, NamedKey, PhysicalKey, TextControlCode,
    UiInput,
};
#[derive(Default)]
pub struct Keyboard {
    held: Vec<KeyDescriptor>,
}
fn physical(key: egui::Key) -> PhysicalKey {
    use egui::Key as K;
    match key {
        K::ArrowDown => PhysicalKey::ArrowDown,
        K::ArrowLeft => PhysicalKey::ArrowLeft,
        K::ArrowRight => PhysicalKey::ArrowRight,
        K::ArrowUp => PhysicalKey::ArrowUp,
        K::Escape => PhysicalKey::Escape,
        K::Tab => PhysicalKey::Tab,
        K::Backspace => PhysicalKey::Backspace,
        K::Enter => PhysicalKey::Enter,
        K::Insert => PhysicalKey::Insert,
        K::Delete => PhysicalKey::Delete,
        K::Home => PhysicalKey::Home,
        K::End => PhysicalKey::End,
        K::PageUp => PhysicalKey::PageUp,
        K::PageDown => PhysicalKey::PageDown,
        K::F1 => PhysicalKey::F1,
        K::F2 => PhysicalKey::F2,
        K::F3 => PhysicalKey::F3,
        K::F4 => PhysicalKey::F4,
        K::F5 => PhysicalKey::F5,
        K::F6 => PhysicalKey::F6,
        K::F7 => PhysicalKey::F7,
        K::F8 => PhysicalKey::F8,
        K::F9 => PhysicalKey::F9,
        K::F10 => PhysicalKey::F10,
        K::F11 => PhysicalKey::F11,
        K::F12 => PhysicalKey::F12,
        K::F13 => PhysicalKey::F13,
        K::F14 => PhysicalKey::F14,
        K::F15 => PhysicalKey::F15,
        K::F16 => PhysicalKey::F16,
        K::F17 => PhysicalKey::F17,
        K::F18 => PhysicalKey::F18,
        K::F19 => PhysicalKey::F19,
        K::F20 => PhysicalKey::F20,
        K::F21 => PhysicalKey::F21,
        K::F22 => PhysicalKey::F22,
        K::F23 => PhysicalKey::F23,
        K::F24 => PhysicalKey::F24,
        K::F25 => PhysicalKey::F25,
        K::F26 => PhysicalKey::F26,
        K::F27 => PhysicalKey::F27,
        K::F28 => PhysicalKey::F28,
        K::F29 => PhysicalKey::F29,
        K::F30 => PhysicalKey::F30,
        K::F31 => PhysicalKey::F31,
        K::F32 => PhysicalKey::F32,
        K::F33 => PhysicalKey::F33,
        K::F34 => PhysicalKey::F34,
        K::F35 => PhysicalKey::F35,
        K::A => PhysicalKey::KeyA,
        K::B => PhysicalKey::KeyB,
        K::C => PhysicalKey::KeyC,
        K::D => PhysicalKey::KeyD,
        K::E => PhysicalKey::KeyE,
        K::F => PhysicalKey::KeyF,
        K::G => PhysicalKey::KeyG,
        K::H => PhysicalKey::KeyH,
        K::I => PhysicalKey::KeyI,
        K::J => PhysicalKey::KeyJ,
        K::K => PhysicalKey::KeyK,
        K::L => PhysicalKey::KeyL,
        K::M => PhysicalKey::KeyM,
        K::N => PhysicalKey::KeyN,
        K::O => PhysicalKey::KeyO,
        K::P => PhysicalKey::KeyP,
        K::Q => PhysicalKey::KeyQ,
        K::R => PhysicalKey::KeyR,
        K::S => PhysicalKey::KeyS,
        K::T => PhysicalKey::KeyT,
        K::U => PhysicalKey::KeyU,
        K::V => PhysicalKey::KeyV,
        K::W => PhysicalKey::KeyW,
        K::X => PhysicalKey::KeyX,
        K::Y => PhysicalKey::KeyY,
        K::Z => PhysicalKey::KeyZ,
        K::Num0 => PhysicalKey::Digit0,
        K::Num1 => PhysicalKey::Digit1,
        K::Num2 => PhysicalKey::Digit2,
        K::Num3 => PhysicalKey::Digit3,
        K::Num4 => PhysicalKey::Digit4,
        K::Num5 => PhysicalKey::Digit5,
        K::Num6 => PhysicalKey::Digit6,
        K::Num7 => PhysicalKey::Digit7,
        K::Num8 => PhysicalKey::Digit8,
        K::Num9 => PhysicalKey::Digit9,
        K::Space => PhysicalKey::Space,
        K::Backtick => PhysicalKey::Backquote,
        K::Backslash => PhysicalKey::Backslash,
        K::Slash => PhysicalKey::Slash,
        K::Comma => PhysicalKey::Comma,
        K::Period => PhysicalKey::Period,
        K::Minus => PhysicalKey::Minus,
        K::Equals => PhysicalKey::Equal,
        K::Semicolon => PhysicalKey::Semicolon,
        K::Quote => PhysicalKey::Quote,
        K::OpenBracket => PhysicalKey::BracketLeft,
        K::CloseBracket => PhysicalKey::BracketRight,
        K::IntlBackslash => PhysicalKey::IntlBackslash,
        K::ShiftLeft => PhysicalKey::ShiftLeft,
        K::ShiftRight => PhysicalKey::ShiftRight,
        K::ControlLeft => PhysicalKey::ControlLeft,
        K::ControlRight => PhysicalKey::ControlRight,
        K::AltLeft => PhysicalKey::AltLeft,
        K::AltRight => PhysicalKey::AltRight,
        K::SuperLeft => PhysicalKey::SuperLeft,
        K::SuperRight => PhysicalKey::SuperRight,
        _ => PhysicalKey::Unknown,
    }
}
fn descriptor(key: egui::Key, code: Option<egui::Key>, shift: bool) -> KeyDescriptor {
    use egui::Key as K;
    let logical_key = match key {
        K::ArrowDown => LogicalKey::Named(NamedKey::ArrowDown),
        K::ArrowLeft => LogicalKey::Named(NamedKey::ArrowLeft),
        K::ArrowRight => LogicalKey::Named(NamedKey::ArrowRight),
        K::ArrowUp => LogicalKey::Named(NamedKey::ArrowUp),
        K::Escape => LogicalKey::Named(NamedKey::Escape),
        K::Tab => LogicalKey::Named(NamedKey::Tab),
        K::Backspace => LogicalKey::Named(NamedKey::Backspace),
        K::Enter => LogicalKey::Named(NamedKey::Enter),
        K::Insert => LogicalKey::Named(NamedKey::Insert),
        K::Delete => LogicalKey::Named(NamedKey::Delete),
        K::Home => LogicalKey::Named(NamedKey::Home),
        K::End => LogicalKey::Named(NamedKey::End),
        K::PageUp => LogicalKey::Named(NamedKey::PageUp),
        K::PageDown => LogicalKey::Named(NamedKey::PageDown),
        K::Copy => LogicalKey::Named(NamedKey::Copy),
        K::Cut => LogicalKey::Named(NamedKey::Cut),
        K::Paste => LogicalKey::Named(NamedKey::Paste),
        K::F1 => LogicalKey::Named(NamedKey::F1),
        K::F2 => LogicalKey::Named(NamedKey::F2),
        K::F3 => LogicalKey::Named(NamedKey::F3),
        K::F4 => LogicalKey::Named(NamedKey::F4),
        K::F5 => LogicalKey::Named(NamedKey::F5),
        K::F6 => LogicalKey::Named(NamedKey::F6),
        K::F7 => LogicalKey::Named(NamedKey::F7),
        K::F8 => LogicalKey::Named(NamedKey::F8),
        K::F9 => LogicalKey::Named(NamedKey::F9),
        K::F10 => LogicalKey::Named(NamedKey::F10),
        K::F11 => LogicalKey::Named(NamedKey::F11),
        K::F12 => LogicalKey::Named(NamedKey::F12),
        K::F13 => LogicalKey::Named(NamedKey::F13),
        K::F14 => LogicalKey::Named(NamedKey::F14),
        K::F15 => LogicalKey::Named(NamedKey::F15),
        K::F16 => LogicalKey::Named(NamedKey::F16),
        K::F17 => LogicalKey::Named(NamedKey::F17),
        K::F18 => LogicalKey::Named(NamedKey::F18),
        K::F19 => LogicalKey::Named(NamedKey::F19),
        K::F20 => LogicalKey::Named(NamedKey::F20),
        K::F21 => LogicalKey::Named(NamedKey::F21),
        K::F22 => LogicalKey::Named(NamedKey::F22),
        K::F23 => LogicalKey::Named(NamedKey::F23),
        K::F24 => LogicalKey::Named(NamedKey::F24),
        K::F25 => LogicalKey::Named(NamedKey::F25),
        K::F26 => LogicalKey::Named(NamedKey::F26),
        K::F27 => LogicalKey::Named(NamedKey::F27),
        K::F28 => LogicalKey::Named(NamedKey::F28),
        K::F29 => LogicalKey::Named(NamedKey::F29),
        K::F30 => LogicalKey::Named(NamedKey::F30),
        K::F31 => LogicalKey::Named(NamedKey::F31),
        K::F32 => LogicalKey::Named(NamedKey::F32),
        K::F33 => LogicalKey::Named(NamedKey::F33),
        K::F34 => LogicalKey::Named(NamedKey::F34),
        K::F35 => LogicalKey::Named(NamedKey::F35),
        K::A => LogicalKey::Character(if shift { 'A' } else { 'a' }),
        K::B => LogicalKey::Character(if shift { 'B' } else { 'b' }),
        K::C => LogicalKey::Character(if shift { 'C' } else { 'c' }),
        K::D => LogicalKey::Character(if shift { 'D' } else { 'd' }),
        K::E => LogicalKey::Character(if shift { 'E' } else { 'e' }),
        K::F => LogicalKey::Character(if shift { 'F' } else { 'f' }),
        K::G => LogicalKey::Character(if shift { 'G' } else { 'g' }),
        K::H => LogicalKey::Character(if shift { 'H' } else { 'h' }),
        K::I => LogicalKey::Character(if shift { 'I' } else { 'i' }),
        K::J => LogicalKey::Character(if shift { 'J' } else { 'j' }),
        K::K => LogicalKey::Character(if shift { 'K' } else { 'k' }),
        K::L => LogicalKey::Character(if shift { 'L' } else { 'l' }),
        K::M => LogicalKey::Character(if shift { 'M' } else { 'm' }),
        K::N => LogicalKey::Character(if shift { 'N' } else { 'n' }),
        K::O => LogicalKey::Character(if shift { 'O' } else { 'o' }),
        K::P => LogicalKey::Character(if shift { 'P' } else { 'p' }),
        K::Q => LogicalKey::Character(if shift { 'Q' } else { 'q' }),
        K::R => LogicalKey::Character(if shift { 'R' } else { 'r' }),
        K::S => LogicalKey::Character(if shift { 'S' } else { 's' }),
        K::T => LogicalKey::Character(if shift { 'T' } else { 't' }),
        K::U => LogicalKey::Character(if shift { 'U' } else { 'u' }),
        K::V => LogicalKey::Character(if shift { 'V' } else { 'v' }),
        K::W => LogicalKey::Character(if shift { 'W' } else { 'w' }),
        K::X => LogicalKey::Character(if shift { 'X' } else { 'x' }),
        K::Y => LogicalKey::Character(if shift { 'Y' } else { 'y' }),
        K::Z => LogicalKey::Character(if shift { 'Z' } else { 'z' }),
        K::Space => LogicalKey::Character(' '),
        K::Colon => LogicalKey::Character(':'),
        K::Comma => LogicalKey::Character(','),
        K::Backslash => LogicalKey::Character('\\'),
        K::Slash => LogicalKey::Character('/'),
        K::Pipe => LogicalKey::Character('|'),
        K::Questionmark => LogicalKey::Character('?'),
        K::Exclamationmark => LogicalKey::Character('!'),
        K::OpenBracket => LogicalKey::Character('['),
        K::CloseBracket => LogicalKey::Character(']'),
        K::OpenCurlyBracket => LogicalKey::Character('{'),
        K::CloseCurlyBracket => LogicalKey::Character('}'),
        K::Backtick => LogicalKey::Character('`'),
        K::Minus => LogicalKey::Character('-'),
        K::Period => LogicalKey::Character('.'),
        K::Plus => LogicalKey::Character('+'),
        K::Equals => LogicalKey::Character('='),
        K::Semicolon => LogicalKey::Character(';'),
        K::Quote => LogicalKey::Character('\''),
        K::Num0 => LogicalKey::Character('0'),
        K::Num1 => LogicalKey::Character('1'),
        K::Num2 => LogicalKey::Character('2'),
        K::Num3 => LogicalKey::Character('3'),
        K::Num4 => LogicalKey::Character('4'),
        K::Num5 => LogicalKey::Character('5'),
        K::Num6 => LogicalKey::Character('6'),
        K::Num7 => LogicalKey::Character('7'),
        K::Num8 => LogicalKey::Character('8'),
        K::Num9 => LogicalKey::Character('9'),
        K::ShiftLeft | K::ShiftRight => LogicalKey::Named(NamedKey::Shift),
        K::ControlLeft | K::ControlRight => LogicalKey::Named(NamedKey::Control),
        K::AltLeft | K::AltRight => LogicalKey::Named(NamedKey::Alt),
        K::SuperLeft | K::SuperRight => LogicalKey::Named(NamedKey::Super),
        _ => LogicalKey::Unknown,
    };
    // The integration does not distinguish main-row/numpad Enter or digits.
    // Preserve that limitation instead of guessing a physical key.
    let physical_key = code.map(physical).unwrap_or(PhysicalKey::Unknown);
    let key_location = match physical_key {
        PhysicalKey::ShiftLeft
        | PhysicalKey::ControlLeft
        | PhysicalKey::AltLeft
        | PhysicalKey::SuperLeft => KeyLocation::Left,
        PhysicalKey::ShiftRight
        | PhysicalKey::ControlRight
        | PhysicalKey::AltRight
        | PhysicalKey::SuperRight => KeyLocation::Right,
        _ => KeyLocation::Standard,
    };
    KeyDescriptor {
        physical_key,
        logical_key,
        key_location,
    }
}
fn control(key: egui::Key, m: egui::Modifiers) -> Option<TextControlCode> {
    use TextControlCode as T;
    use egui::Key as K;
    let ctrl = m.ctrl || (cfg!(target_os = "macos") && m.mac_cmd);
    let shift = m.shift;
    Some(match key {
        K::Enter => T::Enter,
        K::A if ctrl => T::SelectAll,
        K::Backspace if ctrl => T::BackspaceWord,
        K::Backspace => T::Backspace,
        K::Delete if ctrl => T::DeleteWord,
        K::Delete => T::Delete,
        K::ArrowLeft if ctrl && shift => T::SelectLeftWord,
        K::ArrowLeft if ctrl => T::MoveLeftWord,
        K::ArrowLeft if shift => T::SelectLeft,
        K::ArrowLeft => T::MoveLeft,
        K::ArrowRight if ctrl && shift => T::SelectRightWord,
        K::ArrowRight if ctrl => T::MoveRightWord,
        K::ArrowRight if shift => T::SelectRight,
        K::ArrowRight => T::MoveRight,
        K::Home if ctrl && shift => T::SelectLeftDocument,
        K::Home if ctrl => T::MoveLeftDocument,
        K::Home if shift => T::SelectLeftLine,
        K::Home => T::MoveLeftLine,
        K::End if ctrl && shift => T::SelectRightDocument,
        K::End if ctrl => T::MoveRightDocument,
        K::End if shift => T::SelectRightLine,
        K::End => T::MoveRightLine,
        _ => return None,
    })
}
impl Keyboard {
    pub fn release(&mut self, out: &mut Vec<UiInput>) {
        out.extend(self.held.drain(..).map(|key| UiInput::KeyUp { key }));
        if !out.iter().any(|e| matches!(e, UiInput::FocusLost)) {
            out.push(UiInput::FocusLost);
        }
    }
    pub fn event(&mut self, event: &egui::Event, out: &mut Vec<UiInput>) {
        match event {
            egui::Event::Key {
                key,
                physical_key,
                pressed,
                modifiers,
                ..
            } => {
                let key_desc = descriptor(*key, *physical_key, modifiers.shift);
                if *pressed {
                    if !self.held.iter().any(|old| {
                        old.physical_key == key_desc.physical_key
                            && (old.physical_key != PhysicalKey::Unknown
                                || old.logical_key == key_desc.logical_key)
                    }) {
                        self.held.push(key_desc);
                    }
                    out.push(UiInput::KeyDown { key: key_desc });
                    if let Some(code) = control(*key, *modifiers) {
                        out.push(UiInput::TextControl { code });
                    }
                } else {
                    if let Some(at) = self.held.iter().position(|old| {
                        old.physical_key == key_desc.physical_key
                            && (old.physical_key != PhysicalKey::Unknown
                                || old.logical_key == key_desc.logical_key)
                    }) {
                        self.held.remove(at);
                    }
                    out.push(UiInput::KeyUp { key: key_desc });
                }
            }
            egui::Event::Text(text) | egui::Event::Paste(text) => out.extend(
                text.chars()
                    .map(|codepoint| UiInput::TextInput { codepoint }),
            ),
            egui::Event::WindowFocused(true) => out.push(UiInput::FocusGained),
            egui::Event::WindowFocused(false) => self.release(out),
            egui::Event::Ime(egui::ImeEvent::Preedit {
                text,
                active_range_chars,
            }) => {
                // The source runtime expects UTF-8 byte positions; egui reports
                // Unicode scalar offsets. Do not split a multibyte character.
                let byte_at = |at| {
                    text.char_indices()
                        .map(|(i, _)| i)
                        .chain(std::iter::once(text.len()))
                        .nth(at)
                };
                let cursor = active_range_chars
                    .as_ref()
                    .and_then(|r| Some((byte_at(r.start)?, byte_at(r.end)?)));
                out.push(UiInput::Ime(ImeEvent::Preedit(text.clone(), cursor)));
            }
            egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                out.push(UiInput::Ime(ImeEvent::Commit(text.clone())))
            }
            _ => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn key_location_layout_and_text_controls_preserve_distinct_facts() {
        let k = descriptor(egui::Key::A, Some(egui::Key::Q), false);
        assert_eq!(k.physical_key, PhysicalKey::KeyQ);
        assert_eq!(k.logical_key, LogicalKey::Character('a'));
        assert_eq!(
            descriptor(
                egui::Key::ControlRight,
                Some(egui::Key::ControlRight),
                false
            )
            .key_location,
            KeyLocation::Right
        );
        assert_eq!(
            control(
                egui::Key::ArrowLeft,
                egui::Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                }
            ),
            Some(TextControlCode::SelectLeftWord)
        );
        assert_eq!(control(egui::Key::Escape, Default::default()), None);
    }
    #[test]
    fn repeated_key_does_not_stick_after_focus_loss_and_unicode_is_not_duplicated() {
        let mut keyboard = Keyboard::default();
        let mut out = vec![];
        let event = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        keyboard.event(&event, &mut out);
        keyboard.event(&event, &mut out);
        out.clear();
        keyboard.event(&egui::Event::WindowFocused(false), &mut out);
        assert!(matches!(
            out.as_slice(),
            [UiInput::KeyUp { .. }, UiInput::FocusLost]
        ));
        out.clear();
        keyboard.event(&egui::Event::Text("Zoë界".into()), &mut out);
        assert_eq!(out.len(), 4);
        assert!(out.iter().all(|e| matches!(e, UiInput::TextInput { .. })));
    }
}
