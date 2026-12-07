//! The core's first observer paint as styled rows, without replaying terminal input.
use crate::mux::MuxError;
use std::sync::Arc;
use unicode_width::UnicodeWidthChar;

const MAX_ROWS: usize = 1024;
const MAX_COLUMNS: usize = 4096;
const MAX_CELLS: usize = 256 * 1024;

fn invalid() -> MuxError {
    MuxError::Protocol("Unsupported Herdr app observer paint".into())
}

/// `paint_state` appends this mode after the complete Ghostty screen paint.
/// Scan controls so a title or hyperlink cannot impersonate the boundary.
fn end(bytes: &[u8]) -> Result<Option<usize>, MuxError> {
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != 0x1b {
            at += 1;
            continue;
        }
        let start = at;
        let Some(&kind) = bytes.get(at + 1) else {
            return Ok(None);
        };
        at += 2;
        match kind {
            b'[' => {
                let Some(final_at) = bytes[at..].iter().position(|b| (0x40..=0x7e).contains(b))
                else {
                    return Ok(None);
                };
                at += final_at + 1;
                if matches!(&bytes[start..at], b"\x1b[?9001h" | b"\x1b[?9001l") {
                    return Ok(Some(start));
                }
            }
            b']' | b'P' | b'_' => loop {
                match bytes.get(at) {
                    Some(7) => {
                        at += 1;
                        break;
                    }
                    Some(0x1b) if bytes.get(at + 1) == Some(&b'\\') => {
                        at += 2;
                        break;
                    }
                    Some(_) => at += 1,
                    None => return Ok(None),
                }
            },
            _ => (),
        }
    }
    Ok(None)
}

struct Cell {
    text: String,
    style: Arc<String>,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            text: " ".into(),
            style: Arc::default(),
        }
    }
}

#[derive(Default)]
struct Grid {
    rows: Vec<Vec<Cell>>,
    row: usize,
    column: usize,
    style: Arc<String>,
    cells: usize,
}

impl Grid {
    fn write(&mut self, character: char) -> Result<(), MuxError> {
        if self.row >= MAX_ROWS || self.column >= MAX_COLUMNS {
            return Err(invalid());
        }
        let width = character.width().ok_or_else(invalid)?;
        if self.column + width > MAX_COLUMNS {
            return Err(invalid());
        }
        self.rows
            .resize_with(self.rows.len().max(self.row + 1), Vec::new);
        let row = &mut self.rows[self.row];
        if width == 0 {
            if self.column == 0 || self.column > row.len() {
                return Err(invalid());
            }
            let cell = row[..self.column]
                .iter_mut()
                .rev()
                .find(|cell| !cell.text.is_empty())
                .ok_or_else(invalid)?;
            cell.text.push(character);
            return Ok(());
        }
        self.cells += (self.column + width).saturating_sub(row.len());
        if self.cells > MAX_CELLS {
            return Err(invalid());
        }
        row.resize_with(row.len().max(self.column + width), Cell::default);
        row[self.column] = Cell {
            text: character.to_string(),
            style: self.style.clone(),
        };
        for cell in &mut row[self.column + 1..self.column + width] {
            *cell = Cell {
                text: String::new(),
                style: Arc::default(),
            };
        }
        self.column += width;
        Ok(())
    }

    fn csi(&mut self, parameters: &str, final_byte: char) -> Result<(), MuxError> {
        let numbers = || -> Result<Vec<usize>, MuxError> {
            parameters
                .split(';')
                .map(|number| {
                    if number.is_empty() {
                        Ok(1)
                    } else {
                        number.parse().map_err(|_| invalid())
                    }
                })
                .collect()
        };
        match (parameters, final_byte) {
            ("!", 'p') => self.style = Arc::default(),
            // Ghostty restores modifyOtherKeys separately from visual SGR.
            (">4;2", 'm') => (),
            (_, 'm')
                if parameters
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b';' | b':')) =>
            {
                // Store the complete effective SGR history, including resets.
                if parameters.is_empty() || parameters == "0" {
                    self.style = Arc::default();
                } else {
                    if self.style.len() + parameters.len() > 4096 {
                        return Err(invalid());
                    }
                    Arc::make_mut(&mut self.style).push_str(&format!("\x1b[{parameters}m"));
                }
            }
            (_, 'H' | 'f') => {
                let values = numbers()?;
                match values.as_slice() {
                    [row] => {
                        self.row = row.saturating_sub(1);
                        self.column = 0;
                    }
                    [row, col] => {
                        self.row = row.saturating_sub(1);
                        self.column = col.saturating_sub(1);
                    }
                    _ => return Err(invalid()),
                }
            }
            (_, 'G') => {
                let values = numbers()?;
                let [col] = values.as_slice() else {
                    return Err(invalid());
                };
                self.column = col.saturating_sub(1);
            }
            ("2", 'J') => {
                self.rows.clear();
                self.cells = 0;
            }
            ("3", 'J') => (), // Scrollback is outside this history-free paint.
            ("0" | "", 'K') => {
                if let Some(row) = self.rows.get_mut(self.row) {
                    self.cells -= row.len().saturating_sub(self.column);
                    row.truncate(self.column);
                }
            }
            ("3", 'g') => (),
            (_, 'h' | 'l')
                if parameters.starts_with('?')
                    && parameters[1..]
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b == b';') =>
            {
                // Ghostty paints the primary screen before its active alternate screen.
                if final_byte == 'h' && matches!(parameters, "?47" | "?1047" | "?1049") {
                    self.rows.clear();
                    self.row = 0;
                    self.column = 0;
                    self.cells = 0;
                }
            }
            (_, 'u') if parameters.starts_with('=') => (),
            (_, 'q') if parameters.ends_with(' ') => (),
            _ => return Err(invalid()),
        }
        if self.row >= MAX_ROWS || self.column >= MAX_COLUMNS {
            return Err(invalid());
        }
        Ok(())
    }

    fn ansi(self) -> Result<String, MuxError> {
        let mut output = String::new();
        for row in self.rows {
            let mut style = Arc::default();
            for cell in row {
                if cell.style != style {
                    output.push_str("\x1b[0m");
                    output.push_str(&cell.style);
                    style = cell.style;
                }
                output.push_str(&cell.text);
                if output.len() > 8 * 1024 * 1024 {
                    return Err(invalid());
                }
            }
            output.push_str("\x1b[0m\n");
        }
        Ok(output)
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<Option<String>, MuxError> {
    let Some(end) = end(bytes)? else {
        return Ok(None);
    };
    if !bytes.starts_with(b"\x18\x1b[!p") {
        return Err(invalid());
    }
    let text = std::str::from_utf8(&bytes[..end]).map_err(|_| invalid())?;
    let mut characters = text.chars();
    let mut grid = Grid::default();
    while let Some(character) = characters.next() {
        match character {
            '\x18' => (),
            '\r' => grid.column = 0,
            '\n' => {
                grid.row += 1;
                if grid.row >= MAX_ROWS {
                    return Err(invalid());
                }
            }
            '\x1b' => match characters.next().ok_or_else(invalid)? {
                '[' => {
                    let mut parameters = String::new();
                    loop {
                        let next = characters.next().ok_or_else(invalid)?;
                        if ('\x40'..='\x7e').contains(&next) {
                            grid.csi(&parameters, next)?;
                            break;
                        }
                        parameters.push(next);
                    }
                }
                ']' => loop {
                    match characters.next().ok_or_else(invalid)? {
                        '\x07' => break,
                        '\x1b' if characters.next() == Some('\\') => break,
                        _ => (),
                    }
                },
                'H' => (), // Tab-stop setup in a Ghostty first paint.
                _ => return Err(invalid()),
            },
            control if control.is_control() => return Err(invalid()),
            character => grid.write(character)?,
        }
    }
    grid.ansi().map(Some)
}

#[cfg(test)]
mod tests;
