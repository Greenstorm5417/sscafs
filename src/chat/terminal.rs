//! ANSI terminal backend for drawing ratatui UIs over an SSH PTY.

use std::io::{self, Write};

use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use ratatui::style::{Color, Modifier};

pub struct AnsiTerminal {
    pub width: u16,
    pub height: u16,
    buffer: Vec<u8>,
    cursor: (u16, u16),
    mouse_enabled: bool,
}

impl AnsiTerminal {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
            buffer: Vec::with_capacity(16 * 1024),
            cursor: (0, 0),
            mouse_enabled: false,
        }
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.width = width.max(1);
        self.height = height.max(1);
    }

    pub fn take_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buffer)
    }

    pub fn enter(&mut self, mouse: bool) {
        self.mouse_enabled = mouse;
        // Alternate screen, hide cursor, optional mouse
        let _ = write!(
            self.buffer,
            "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H\x1b[?2004h"
        );
        if mouse {
            let _ = write!(self.buffer, "\x1b[?1000h\x1b[?1002h\x1b[?1006h");
        }
    }

    pub fn leave(&mut self) {
        if self.mouse_enabled {
            let _ = write!(self.buffer, "\x1b[?1006l\x1b[?1002l\x1b[?1000l");
        }
        let _ = write!(
            self.buffer,
            "\x1b[?2004l\x1b[?25h\x1b[?1049l\x1b[0m"
        );
    }
}

impl Write for AnsiTerminal {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Backend for AnsiTerminal {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut last_style: Option<(Color, Color, Modifier)> = None;
        for (x, y, cell) in content {
            if self.cursor != (x, y) {
                write!(self.buffer, "\x1b[{};{}H", y + 1, x + 1)?;
                self.cursor = (x, y);
            }
            let fg = cell.fg;
            let bg = cell.bg;
            let modif = cell.modifier;
            let style = (fg, bg, modif);
            if last_style != Some(style) {
                write_style(&mut self.buffer, fg, bg, modif)?;
                last_style = Some(style);
            }
            let symbol = cell.symbol();
            self.buffer.extend_from_slice(symbol.as_bytes());
            let w = unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
            self.cursor.0 = self.cursor.0.saturating_add(w);
        }
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        write!(self.buffer, "\x1b[?25l")?;
        Ok(())
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        write!(self.buffer, "\x1b[?25h")?;
        Ok(())
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        Ok(Position {
            x: self.cursor.0,
            y: self.cursor.1,
        })
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        let p = position.into();
        write!(self.buffer, "\x1b[{};{}H", p.y + 1, p.x + 1)?;
        self.cursor = (p.x, p.y);
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        write!(self.buffer, "\x1b[2J\x1b[H")?;
        self.cursor = (0, 0);
        Ok(())
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        match clear_type {
            ClearType::All => write!(self.buffer, "\x1b[2J")?,
            ClearType::AfterCursor => write!(self.buffer, "\x1b[J")?,
            ClearType::BeforeCursor => write!(self.buffer, "\x1b[1J")?,
            ClearType::CurrentLine => write!(self.buffer, "\x1b[2K")?,
            ClearType::UntilNewLine => write!(self.buffer, "\x1b[K")?,
        }
        Ok(())
    }

    fn size(&self) -> Result<Size, Self::Error> {
        Ok(Size {
            width: self.width,
            height: self.height,
        })
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        Ok(WindowSize {
            columns_rows: Size {
                width: self.width,
                height: self.height,
            },
            pixels: Size {
                width: 0,
                height: 0,
            },
        })
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

fn write_style(out: &mut Vec<u8>, fg: Color, bg: Color, modifier: Modifier) -> io::Result<()> {
    write!(out, "\x1b[0")?;
    if modifier.contains(Modifier::BOLD) {
        write!(out, ";1")?;
    }
    if modifier.contains(Modifier::DIM) {
        write!(out, ";2")?;
    }
    if modifier.contains(Modifier::ITALIC) {
        write!(out, ";3")?;
    }
    if modifier.contains(Modifier::UNDERLINED) {
        write!(out, ";4")?;
    }
    if modifier.contains(Modifier::REVERSED) {
        write!(out, ";7")?;
    }
    write_color(out, true, fg)?;
    write_color(out, false, bg)?;
    write!(out, "m")?;
    Ok(())
}

fn write_color(out: &mut Vec<u8>, fg: bool, color: Color) -> io::Result<()> {
    let base = if fg { 30 } else { 40 };
    match color {
        Color::Reset => {}
        Color::Black => write!(out, ";{base}")?,
        Color::Red => write!(out, ";{}", base + 1)?,
        Color::Green => write!(out, ";{}", base + 2)?,
        Color::Yellow => write!(out, ";{}", base + 3)?,
        Color::Blue => write!(out, ";{}", base + 4)?,
        Color::Magenta => write!(out, ";{}", base + 5)?,
        Color::Cyan => write!(out, ";{}", base + 6)?,
        Color::Gray | Color::White => write!(out, ";{}", base + 7)?,
        Color::DarkGray => write!(out, ";{}", if fg { 90 } else { 100 })?,
        Color::LightRed => write!(out, ";{}", if fg { 91 } else { 101 })?,
        Color::LightGreen => write!(out, ";{}", if fg { 92 } else { 102 })?,
        Color::LightYellow => write!(out, ";{}", if fg { 93 } else { 103 })?,
        Color::LightBlue => write!(out, ";{}", if fg { 94 } else { 104 })?,
        Color::LightMagenta => write!(out, ";{}", if fg { 95 } else { 105 })?,
        Color::LightCyan => write!(out, ";{}", if fg { 96 } else { 106 })?,
        Color::Rgb(r, g, b) => {
            let code = if fg { 38 } else { 48 };
            write!(out, ";{code};2;{r};{g};{b}")?;
        }
        Color::Indexed(i) => {
            let code = if fg { 38 } else { 48 };
            write!(out, ";{code};5;{i}")?;
        }
    }
    Ok(())
}
