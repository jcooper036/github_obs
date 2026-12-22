use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    ExtendLeft,
    ExtendRight,
    Select,
    SelectAlike,
    Toggle,
    Enqueue,
    Dequeue,
    Stack,
    Enter,
    Merge,
    Close,
    Review,
    AgentReview,
    Chat,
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
    let shifted = event.modifiers.contains(KeyModifiers::SHIFT);
    match event.code {
        KeyCode::Left if shifted => Some(Key::ExtendLeft),
        KeyCode::Right if shifted => Some(Key::ExtendRight),
        KeyCode::Left | KeyCode::Char('h') => Some(Key::Left),
        KeyCode::Right | KeyCode::Char('l') => Some(Key::Right),
        KeyCode::Up | KeyCode::Char('k') => Some(Key::Up),
        KeyCode::Down | KeyCode::Char('j') => Some(Key::Down),
        KeyCode::Enter => Some(Key::Enter),
        KeyCode::Esc => Some(Key::Escape),
        KeyCode::Char('m') => Some(Key::Merge),
        KeyCode::Char('x') => Some(Key::Close),
        KeyCode::Char('r') => Some(Key::Review),
        KeyCode::Char('g') => Some(Key::AgentReview),
        KeyCode::Char('c') => Some(Key::Chat),
        KeyCode::Char('v') => Some(Key::Select),
        KeyCode::Char(' ') => Some(Key::Toggle),
        KeyCode::Char('q') => Some(Key::Enqueue),
        KeyCode::Char('u') => Some(Key::Dequeue),
        KeyCode::Char('s') => Some(Key::Stack),
        KeyCode::Char('*') => Some(Key::SelectAlike),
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
        assert_eq!(read(&press(KeyCode::Up)), Some(Key::Up));
        assert_eq!(read(&press(KeyCode::Char('k'))), Some(Key::Up));
        assert_eq!(read(&press(KeyCode::Down)), Some(Key::Down));
        assert_eq!(read(&press(KeyCode::Char('j'))), Some(Key::Down));
    }

    #[test]
    fn action_keys_are_recognised() {
        assert_eq!(read(&press(KeyCode::Enter)), Some(Key::Enter));
        assert_eq!(read(&press(KeyCode::Esc)), Some(Key::Escape));
        assert_eq!(read(&press(KeyCode::Char('m'))), Some(Key::Merge));
        assert_eq!(read(&press(KeyCode::Char('x'))), Some(Key::Close));
        assert_eq!(read(&press(KeyCode::Char('r'))), Some(Key::Review));
        assert_eq!(read(&press(KeyCode::Char('g'))), Some(Key::AgentReview));
        assert_eq!(read(&press(KeyCode::Char('c'))), Some(Key::Chat));
        assert_eq!(read(&press(KeyCode::Char('a'))), None);
        assert_eq!(read(&press(KeyCode::Char('z'))), None);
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

    #[test]
    fn selection_keys_are_recognised() {
        let shift = |code| KeyEvent::new(code, KeyModifiers::SHIFT);
        assert_eq!(read(&shift(KeyCode::Left)), Some(Key::ExtendLeft));
        assert_eq!(read(&shift(KeyCode::Right)), Some(Key::ExtendRight));
        assert_eq!(read(&press(KeyCode::Char('v'))), Some(Key::Select));
        assert_eq!(read(&shift(KeyCode::Char('*'))), Some(Key::SelectAlike));
        assert_eq!(read(&press(KeyCode::Char('*'))), Some(Key::SelectAlike));
    }
}
