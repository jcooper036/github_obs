use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Left,
    Right,
    Enter,
    Merge,
    Review,
    Approve,
    Escape,
    Quit,
}

pub fn read(event: &KeyEvent) -> Option<Key> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    if event.modifiers.contains(KeyModifiers::CONTROL) {
        return (event.code == KeyCode::Char('c')).then_some(Key::Quit);
    }
    match event.code {
        KeyCode::Left | KeyCode::Char('h') => Some(Key::Left),
        KeyCode::Right | KeyCode::Char('l') => Some(Key::Right),
        KeyCode::Enter => Some(Key::Enter),
        KeyCode::Esc => Some(Key::Escape),
        KeyCode::Char('m') => Some(Key::Merge),
        KeyCode::Char('r') => Some(Key::Review),
        KeyCode::Char('a') => Some(Key::Approve),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn arrows_and_vi_keys_move() {
        assert_eq!(read(&press(KeyCode::Left)), Some(Key::Left));
        assert_eq!(read(&press(KeyCode::Char('h'))), Some(Key::Left));
        assert_eq!(read(&press(KeyCode::Right)), Some(Key::Right));
        assert_eq!(read(&press(KeyCode::Char('l'))), Some(Key::Right));
    }

    #[test]
    fn action_keys_are_recognised() {
        assert_eq!(read(&press(KeyCode::Enter)), Some(Key::Enter));
        assert_eq!(read(&press(KeyCode::Esc)), Some(Key::Escape));
        assert_eq!(read(&press(KeyCode::Char('m'))), Some(Key::Merge));
        assert_eq!(read(&press(KeyCode::Char('r'))), Some(Key::Review));
        assert_eq!(read(&press(KeyCode::Char('a'))), Some(Key::Approve));
        assert_eq!(read(&press(KeyCode::Char('x'))), None);
    }

    #[test]
    fn control_chords_only_quit() {
        let chord = |letter| KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL);
        assert_eq!(read(&chord('c')), Some(Key::Quit));
        assert_eq!(read(&chord('m')), None);
    }

    #[test]
    fn key_releases_are_ignored() {
        let release =
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
        assert_eq!(read(&release), None);
    }
}
