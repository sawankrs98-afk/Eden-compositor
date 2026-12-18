use std::collections::HashSet;
use winit::keyboard::KeyCode;

#[derive(Default)]
pub struct Keyboard {
    held: HashSet<KeyCode>,
    shortcuts: HashSet<KeyCode>,
}

impl Keyboard {
    pub fn alt(&self) -> bool {
        self.held.contains(&KeyCode::AltLeft) || self.held.contains(&KeyCode::AltRight)
    }

    pub fn shortcut(&mut self, key: KeyCode, pressed: bool) -> bool {
        if !pressed {
            self.held.remove(&key);
            return self.shortcuts.remove(&key);
        }
        if self.alt() && matches!(key, KeyCode::Enter | KeyCode::F4) {
            self.shortcuts.insert(key);
            return true;
        }
        self.held.insert(key);
        false
    }

    pub fn release_all(&mut self) -> Vec<KeyCode> {
        self.shortcuts.clear();
        self.held.drain().collect()
    }
}

#[test]
fn release_alt_before_enter() {
    let mut keyboard = Keyboard::default();
    assert!(!keyboard.shortcut(KeyCode::AltLeft, true));
    assert!(keyboard.shortcut(KeyCode::Enter, true));
    assert!(!keyboard.shortcut(KeyCode::AltLeft, false));
    assert!(keyboard.shortcut(KeyCode::Enter, false));
    assert!(!keyboard.shortcut(KeyCode::Enter, true));
}

#[test]
fn typing_goes_to_client() {
    let mut keyboard = Keyboard::default();
    for code in [
        KeyCode::Space,
        KeyCode::ArrowLeft,
        KeyCode::Escape,
        KeyCode::KeyA,
    ] {
        assert!(!keyboard.shortcut(code, true));
        assert!(!keyboard.shortcut(code, false));
    }
}
