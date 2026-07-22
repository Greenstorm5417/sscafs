//! Minimal VT100-ish keyboard parser for SSH PTY input.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Delete,
    Esc,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Ctrl(char),
    Mouse(MouseEvent),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub column: u16,
    pub row: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Down,
    Up,
    Drag,
    ScrollUp,
    ScrollDown,
}

pub struct InputParser {
    buf: Vec<u8>,
}

impl InputParser {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn push(&mut self, data: &[u8]) -> Vec<Key> {
        self.buf.extend_from_slice(data);
        let mut keys = Vec::new();
        loop {
            match self.try_parse() {
                ParseResult::Key(k) => keys.push(k),
                ParseResult::NeedMore => break,
                ParseResult::Skip(n) => {
                    self.buf.drain(..n);
                }
            }
        }
        keys
    }

    fn try_parse(&mut self) -> ParseResult {
        if self.buf.is_empty() {
            return ParseResult::NeedMore;
        }
        let b0 = self.buf[0];
        match b0 {
            0x03 => {
                self.buf.remove(0);
                ParseResult::Key(Key::Ctrl('c'))
            }
            0x04 => {
                self.buf.remove(0);
                ParseResult::Key(Key::Ctrl('d'))
            }
            0x09 => {
                self.buf.remove(0);
                ParseResult::Key(Key::Tab)
            }
            0x0d | 0x0a => {
                self.buf.remove(0);
                ParseResult::Key(Key::Enter)
            }
            0x7f | 0x08 => {
                self.buf.remove(0);
                ParseResult::Key(Key::Backspace)
            }
            0x1b => self.parse_escape(),
            b if b < 0x20 => {
                self.buf.remove(0);
                let c = (b + 0x60) as char;
                ParseResult::Key(Key::Ctrl(c))
            }
            _ => {
                // UTF-8
                let width = utf8_width(b0);
                if self.buf.len() < width {
                    return ParseResult::NeedMore;
                }
                let slice = &self.buf[..width];
                if let Ok(s) = std::str::from_utf8(slice) {
                    let ch = s.chars().next().unwrap_or('\u{FFFD}');
                    self.buf.drain(..width);
                    ParseResult::Key(Key::Char(ch))
                } else {
                    ParseResult::Skip(1)
                }
            }
        }
    }

    fn parse_escape(&mut self) -> ParseResult {
        if self.buf.len() == 1 {
            // Could be bare Esc; wait briefly isn't possible here — treat lone ESC if no more
            // Callers push chunks; if only ESC, leave it until more arrives or flush.
            return ParseResult::NeedMore;
        }
        if self.buf[1] == b'[' {
            return self.parse_csi();
        }
        if self.buf[1] == b'O' {
            if self.buf.len() < 3 {
                return ParseResult::NeedMore;
            }
            let key = match self.buf[2] {
                b'A' => Key::Up,
                b'B' => Key::Down,
                b'C' => Key::Right,
                b'D' => Key::Left,
                b'H' => Key::Home,
                b'F' => Key::End,
                _ => {
                    self.buf.drain(..3);
                    return ParseResult::Key(Key::Esc);
                }
            };
            self.buf.drain(..3);
            return ParseResult::Key(key);
        }
        // Alt+key — skip for now
        self.buf.remove(0);
        ParseResult::Key(Key::Esc)
    }

    fn parse_csi(&mut self) -> ParseResult {
        // Find final byte
        let mut idx = 2;
        while idx < self.buf.len() {
            let b = self.buf[idx];
            if (0x40..=0x7e).contains(&b) {
                let seq = &self.buf[2..idx];
                let final_b = b;
                let key = decode_csi(seq, final_b);
                self.buf.drain(..=idx);
                return match key {
                    Some(k) => ParseResult::Key(k),
                    None => ParseResult::Skip(0), // already drained
                };
            }
            idx += 1;
            if idx > 64 {
                self.buf.remove(0);
                return ParseResult::Skip(0);
            }
        }
        ParseResult::NeedMore
    }

    /// Treat a buffered lone ESC as Esc key (on timeout / flush).
    pub fn flush_esc(&mut self) -> Option<Key> {
        if self.buf.len() == 1 && self.buf[0] == 0x1b {
            self.buf.clear();
            Some(Key::Esc)
        } else {
            None
        }
    }
}

enum ParseResult {
    Key(Key),
    NeedMore,
    Skip(usize),
}

fn decode_csi(params: &[u8], final_b: u8) -> Option<Key> {
    let s = std::str::from_utf8(params).unwrap_or("");
    match final_b {
        b'A' => Some(Key::Up),
        b'B' => Some(Key::Down),
        b'C' => Some(Key::Right),
        b'D' => Some(Key::Left),
        b'H' => Some(Key::Home),
        b'F' => Some(Key::End),
        b'~' => match s.split(';').next().unwrap_or("") {
            "1" | "7" => Some(Key::Home),
            "4" | "8" => Some(Key::End),
            "3" => Some(Key::Delete),
            "5" => Some(Key::PageUp),
            "6" => Some(Key::PageDown),
            _ => None,
        },
        b'M' | b'm' => parse_mouse(s, final_b == b'M'),
        _ => None,
    }
}

fn parse_mouse(s: &str, legacy: bool) -> Option<Key> {
    // SGR: <btn;col;row M/m
    let body = s.strip_prefix('<').unwrap_or(s);
    let mut parts = body.split(';');
    let btn: u32 = parts.next()?.parse().ok()?;
    let col: u16 = parts.next()?.parse().ok()?;
    let row: u16 = parts.next()?.parse().ok()?;
    let kind = if (btn & 64) != 0 {
        if (btn & 1) != 0 {
            MouseKind::ScrollDown
        } else {
            MouseKind::ScrollUp
        }
    } else if !legacy {
        MouseKind::Up
    } else if (btn & 32) != 0 {
        MouseKind::Drag
    } else {
        MouseKind::Down
    };
    let _ = legacy;
    Some(Key::Mouse(MouseEvent {
        kind,
        column: col.saturating_sub(1),
        row: row.saturating_sub(1),
    }))
}

fn utf8_width(b0: u8) -> usize {
    if b0 < 0x80 {
        1
    } else if b0 & 0xe0 == 0xc0 {
        2
    } else if b0 & 0xf0 == 0xe0 {
        3
    } else if b0 & 0xf8 == 0xf0 {
        4
    } else {
        1
    }
}
