// SPDX-License-Identifier: GPL-3.0-or-later
//! Host text-input routing for the original CLIK and CAS name focus signals.
use crate::{HostBridge, HostReply, HostRequest, HostValue as V, UiInput};
use external_cas_fidelity::installed::SourcePin;
use std::sync::Mutex;
use crate::skewer_event::reviewed_cas_provider::{classify, pinned};

const GENERAL: &str = "SetTextFieldInput";
const CAS_NAME: &str = "CASTextFieldFocusChange";

#[derive(Default)]
struct State {
    general: Option<bool>,
    name: Option<bool>,
    window_unfocused: bool,
}

#[derive(Default)]
pub(crate) struct TextInputFocus {
    clik: bool,
    name_field: bool,
    state: Mutex<State>,
}

impl TextInputFocus {
    pub(crate) fn for_movies(pins: &[SourcePin]) -> Self {
        let root = pinned(pins, 0x931c_3320_f314_d6b8,
            "9c097fcefcf77619920612bca6c40d916d4a43ae3d1198049f07fc7d8d3c0ac5",
        );
        let clik = root && classify(pins).is_some();
        let name_field = clik && pinned(pins, 0xebdf_1e85_1661_e92b,
            "da908773e83eea83724b6abaebaca5bdf4d11dde1af3ad9fab60296c616f2a45",
        );
        Self { clik, name_field, state: Mutex::default() }
    }

    pub(crate) fn reply(&self, request: &HostRequest) -> Option<HostReply> {
        if !matches!(request.name.as_str(), GENERAL | CAS_NAME) {
            return None;
        }
        if request.bridge != HostBridge::CallGameService {
            return Some(HostReply::Unavailable("Original text focus uses CallGameService".into()));
        }
        let focus = match (request.name.as_str(), request.args.as_slice()) {
            (GENERAL, [V::String(name), V::Bool(focus), V::Bool(false)])
                if self.clik && name == GENERAL => Some((*focus, false)),
            (CAS_NAME, [V::String(name), V::Object(payload), V::Bool(asynchronous)])
                if self.name_field && name == CAS_NAME && payload.len() == 1 => {
                    match payload.get("hasFocus") {
                        Some(V::Bool(focus)) if *asynchronous != *focus => Some((*focus, true)),
                        _ => None,
                    }
                }
            _ => None,
        };
        let Some((focused, name_field)) = focus else {
            return Some(HostReply::Unavailable("Original text focus provider or request differs".into()));
        };
        let Ok(mut state) = self.state.lock() else {
            return Some(HostReply::Unavailable("Original text focus state is unavailable".into()));
        };
        if name_field {
            state.name = Some(focused);
        } else {
            state.general = Some(focused);
        }
        // Both original notification call sites discard their reply.
        Some(HostReply::Value(V::Undefined))
    }

    pub(crate) fn accepts(&self, input: &UiInput) -> bool {
        match input {
            UiInput::FocusLost | UiInput::FocusGained => {
                if let Ok(mut state) = self.state.lock() {
                    *state = State {
                        window_unfocused: matches!(input, UiInput::FocusLost),
                        ..Default::default()
                    };
                }
                true
            }
            UiInput::TextInput { .. } | UiInput::TextControl { .. } | UiInput::Ime(_) => {
                self.state.lock().is_ok_and(|state| {
                    !state.window_unfocused
                        && (state.general == Some(true) || state.name == Some(true)
                            || (state.general.is_none() && state.name.is_none()))
                })
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(name: &str, value: V, asynchronous: bool) -> HostRequest {
        HostRequest {
            request_id: 1,
            bridge: HostBridge::CallGameService,
            name: name.into(),
            args: vec![V::String(name.into()), value, V::Bool(asynchronous)],
        }
    }

    #[test]
    fn routes_text_in_original_focus_and_preserves_native_window_events() {
        let focus = TextInputFocus { clik: true, name_field: true, ..Default::default() };
        let text = UiInput::TextInput { codepoint: 'é' };
        let ime = UiInput::Ime(crate::ImeEvent::Commit("é".into()));
        let name = |has_focus, asynchronous| request(
            CAS_NAME, V::Object([("hasFocus".into(), V::Bool(has_focus))].into()), asynchronous,
        );
        assert!(focus.accepts(&text));
        assert!(matches!(focus.reply(&request(GENERAL, V::Bool(false), false)), Some(HostReply::Value(V::Undefined))));
        assert!(!focus.accepts(&text));
        assert!(!focus.accepts(&ime));
        assert!(focus.accepts(&UiInput::MouseLeave));
        assert!(matches!(focus.reply(&name(true, true)), Some(HostReply::Unavailable(_))));
        assert!(!focus.accepts(&text));
        assert!(matches!(focus.reply(&name(true, false)), Some(HostReply::Value(V::Undefined))));
        assert!(focus.accepts(&text));
        assert!(focus.accepts(&ime));
        assert!(matches!(focus.reply(&name(false, true)), Some(HostReply::Value(V::Undefined))));
        assert!(!focus.accepts(&text));
        assert!(focus.accepts(&UiInput::FocusLost));
        assert!(matches!(focus.reply(&request(GENERAL, V::Bool(true), false)), Some(HostReply::Value(V::Undefined))));
        assert!(!focus.accepts(&ime));
        assert!(focus.accepts(&UiInput::FocusGained));
        assert!(focus.accepts(&text));
    }

    #[test]
    #[ignore = "requires the reviewed QA21 UI package and selected CASLibrary override"]
    fn installed_movies_qualify_original_text_focus_callbacks() {
        use external_cas_assets::PackageIndex;
        use external_cas_fidelity::installed::load_movie;
        let base = std::env::var_os("EXTERNAL_CAS_FOCUS_UI_PACKAGE").expect("select installed UI");
        let override_path = std::env::var_os("EXTERNAL_CAS_FOCUS_LIBRARY_PACKAGE").expect("select QA21 CASLibrary provider");
        let base = PackageIndex::open(base).unwrap();
        let selected = PackageIndex::open(override_path).unwrap();
        let mut pins = [
            load_movie(&base, "UIContainer").unwrap().pin,
            load_movie(&selected, "CASLibrary").unwrap().pin,
            load_movie(&base, "CASNameField").unwrap().pin,
            load_movie(&selected, "CASCustomizer").unwrap().pin,
        ];
        let focus = TextInputFocus::for_movies(&pins);
        assert!(focus.clik && focus.name_field);
        let input = request(GENERAL, V::Bool(true), false);
        assert!(matches!(focus.reply(&input), Some(HostReply::Value(V::Undefined))));
        pins[1].payload_sha256.clear();
        let changed = TextInputFocus::for_movies(&pins);
        assert!(matches!(changed.reply(&input), Some(HostReply::Unavailable(_))));
    }
}
