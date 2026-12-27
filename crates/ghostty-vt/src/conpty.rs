//! Resizing a terminal whose program runs on Windows' ConPTY.
//!
//! ConPTY keeps a screen of its own and no history. A resize reflows that
//! screen without a word, and everything after it is placed on the result:
//! rows that left the screen never come back, a taller screen gets blank rows
//! at the bottom, and a line that began in the history is only what is left of
//! it on the screen. Ghostty's own reflow knows the history and keeps blanks
//! that ConPTY drops, so after some resizes the two would disagree about which
//! row is which, and what is typed next would land in the middle of old
//! output. `Screen::resized` is ConPTY's reflow (TextBuffer::Reflow in
//! microsoft/terminal); where Ghostty's result differs, the screen is
//! rewritten to match it.
use super::*;

#[cfg(test)]
#[path = "conpty_tests.rs"]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Wide {
    #[default]
    Narrow,
    /// The first half of a two-cell character, and its second.
    Lead,
    Tail,
    /// The last cell of a wrapped row, left blank: a two-cell one didn't fit.
    Unused,
}

#[derive(Clone, Copy, Debug, Default)]
struct Cell {
    /// Its first codepoint; a space for one never written.
    text: char,
    wide: Wide,
    /// Written or colored: worth repeating even where it is blank.
    shown: bool,
    /// Its place on the screen before the resize.
    from: Option<(u16, u16)>,
}

const BLANK: Cell = Cell { text: ' ', wide: Wide::Narrow, shown: false, from: None };

impl Cell {
    fn same(&self, other: &Cell) -> bool {
        (self.text, self.wide) == (other.text, other.wide)
    }
}

#[derive(Clone, Debug, Default)]
struct Row {
    cells: Vec<Cell>,
    /// Its text goes on in the next row.
    wraps: bool,
    /// It goes on from the row before it in the order they were made.
    joins: bool,
}

impl Row {
    fn blank(cols: usize) -> Row {
        Row { cells: vec![BLANK; cols], ..Row::default() }
    }

    /// ConPTY's MeasureRight: a wrapped row is full, others end at their last
    /// character that isn't a space.
    fn width(&self) -> usize {
        if self.wraps {
            return self.cells.len() - self.cells.last().is_some_and(|c| c.wide == Wide::Unused) as usize;
        }
        self.cells.iter().rposition(|c| c.text != ' ' || c.wide != Wide::Narrow).map_or(0, |at| at + 1)
    }

    fn same(&self, other: &Row) -> bool {
        let width = self.width();
        self.wraps == other.wraps
            && width == other.width()
            && self.cells.iter().zip(&other.cells).take(width).all(|(a, b)| a.same(b))
    }
}

#[derive(Clone, Debug, Default)]
struct Screen {
    rows: Vec<Row>,
    /// Column, row.
    cursor: (usize, usize),
}

impl Screen {
    fn cols(&self) -> usize {
        self.rows.first().map_or(0, |r| r.cells.len())
    }

    fn same(&self, rows: &[Row]) -> bool {
        self.rows.len() == rows.len() && self.rows.iter().zip(rows).all(|(a, b)| a.same(b))
    }

    /// What ConPTY's screen is after a resize, and the rows that left it, oldest
    /// first. It takes the new width at the greater height, then the height.
    fn resized(&self, cols: usize, rows: usize) -> (Vec<Row>, Screen) {
        let (mut gone, mut screen) = (Vec::new(), self.clone());
        for height in [rows.max(self.rows.len()), rows] {
            if (screen.cols(), screen.rows.len()) != (cols, height) {
                let (left, next) = screen.reflowed(cols, height);
                gone.extend(left);
                screen = next;
            }
        }
        (gone, screen)
    }

    /// TextBuffer::Reflow. Its new rows are a ring: a row past the height takes
    /// the place of the oldest.
    fn reflowed(&self, cols: usize, height: usize) -> (Vec<Row>, Screen) {
        let cursor = (self.cursor.0.min(self.cols() - 1), self.cursor.1.min(self.rows.len() - 1));
        let last = self.rows.iter().rposition(|r| r.width() > 0).unwrap_or(0).max(cursor.1);
        let mut ring = vec![(0, Row::blank(cols)); height];
        let mut gone: Vec<(usize, Row)> = Vec::new();
        let (mut x, mut y) = (0, 0);
        // The cursor's row is never overwritten: what doesn't fit below is lost.
        let (mut at, mut limit) = ((0, 0), usize::MAX);
        ring[0].1.joins = self.rows[0].joins;
        for (from_y, row) in self.rows.iter().enumerate().take(last + 1) {
            if y >= limit {
                break;
            }
            // The blanks before the cursor belong to its line.
            let end = if from_y == cursor.1 { row.width().max(cursor.0 + 1) } else { row.width() };
            let mut from = 0;
            loop {
                let mut joins = false;
                if x >= cols {
                    ring[y % height].1.wraps = true;
                    (x, y, joins) = (0, y + 1, true);
                }
                if x == 0 && y >= height {
                    if y >= limit {
                        break;
                    }
                    gone.push(std::mem::replace(&mut ring[y % height], (y, Row::blank(cols))));
                }
                let (number, into) = &mut ring[y % height];
                *number = y;
                into.joins |= joins;
                let mut n = (cols - x).min(end.saturating_sub(from));
                let split = row.cells.get(from + n).is_some_and(|c| n > 0 && c.wide == Wide::Tail);
                n -= split as usize;
                into.cells[x..x + n].copy_from_slice(&row.cells[from..from + n]);
                // Only the cursor's row takes its unused cell along, as a space.
                into.cells[x..x + n].iter_mut().filter(|c| c.wide == Wide::Unused).for_each(|c| *c = BLANK);
                if split {
                    into.cells[x + n] = Cell { wide: Wide::Unused, ..BLANK };
                } else if from + n == end && !row.wraps {
                    // The colors after the text stay, as far as there is room.
                    let rest = row.cells[from + n..].iter().zip(&mut into.cells[x + n..]);
                    rest.for_each(|(from, into)| *into = *from);
                }
                if from_y == cursor.1 && cursor.0 >= from {
                    let column = (cursor.0 - from + x).min(cols - 1);
                    at = (column - (into.cells[column].wide == Wide::Tail) as usize, y);
                    limit = y + height;
                }
                from += n;
                x = if split { cols } else { x + n };
                if from >= end {
                    break;
                }
            }
            if !row.wraps {
                (x, y) = (0, y + 1);
            }
        }
        y += (x != 0) as usize;
        if y > height {
            let first = y % height;
            ring.rotate_left(first);
            at.1 = (at.1 + height - first) % height;
        }
        // A row that no longer follows the one it went on from starts its own line.
        let mut before: Option<usize> = None;
        for (number, row) in gone.iter_mut().chain(&mut ring) {
            row.joins &= before.map_or(0, |n| n + 1) == *number;
            before = Some(*number);
        }
        // On the screen a row that wraps goes on in the next, whichever that is:
        // where text below the cursor was lost, ConPTY joins what is left.
        for y in 1..height {
            let wide = ring[y].1.cells[0].wide == Wide::Lead;
            let row = &mut ring[y - 1].1;
            // Ours ends a row early only for a wide character that follows.
            row.cells.iter_mut().filter(|c| c.wide == Wide::Unused && !wide).for_each(|c| *c = BLANK);
            ring[y].1.joins = row.wraps;
        }
        let rows = |numbered: Vec<(usize, Row)>| numbered.into_iter().map(|(_, row)| row).collect();
        (rows(gone), Screen { rows: rows(ring), cursor: at })
    }
}

/// The primary screen behind an alternate one. ConPTY resizes it once, from
/// what it was to the size it has when the program leaves the alternate screen.
pub(super) struct Behind {
    before: Screen,
    /// `before` alone in a terminal, to read its colors from.
    source: Terminal,
    top: Tracked,
    /// What the last resize made of it, and where it left the saved cursor: a
    /// program that changed either left the alternate screen in between.
    after: (Vec<Row>, (usize, usize)),
}

/// Follows a row through reflows.
struct Tracked(ffi::TrackedGridRef);

impl Tracked {
    /// Column and row, counted from the oldest row of the history.
    fn at(&self) -> Option<(usize, usize)> {
        let mut at = ffi::Coord::default();
        let rc = unsafe { ffi::ghostty_tracked_grid_ref_point(self.0, ffi::POINT_SCREEN, &mut at) };
        (rc == ffi::SUCCESS).then_some((at.x as usize, at.y as usize))
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        unsafe { ffi::ghostty_tracked_grid_ref_free(self.0) }
    }
}

/// How the program writes next: colors, link, protection and character sets.
struct Pen {
    state: Vec<u8>,
    origin: bool,
}

const MODE_INSERT: u16 = 0x8000 | 4;
const MODE_ORIGIN: u16 = 6;
const MODE_WRAP: u16 = 7;
/// The pen of a fresh terminal, its character sets spelled out.
const PLAIN_PEN: &str = "\x1b[0m\x1b]8;;\x1b\\\x1b[0\"q\x1b(B\x1b)B\x1b*B\x1b+B\x0f\x1b}";

impl Terminal {
    /// `resize` for a terminal on ConPTY: the screen and cursor become what
    /// ConPTY's are after the same resize, and the rows that left the screen
    /// are the newest of the history. Between two bytes of a sequence, only
    /// Ghostty's reflow without rows from the history.
    pub fn resize_console(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        self.pull_history(false);
        if self.size() == (cols, rows) || cols == 1 || !self.at_ground() {
            return self.resize(cols, rows);
        }
        let (wrap, insert) = (self.mode(MODE_WRAP), self.mode(MODE_INSERT));
        self.write(b"\x1b[?7h\x1b[4l");
        // Ghostty clears a prompt its shell would draw again; ConPTY keeps it.
        let mut prompt = false;
        unsafe { ffi::ghostty_terminal_get(self.raw, ffi::DATA_CURSOR_AT_PROMPT, (&raw mut prompt).cast()) };
        if prompt {
            self.write(b"\x1b]133;D\x1b\\");
        }
        let margins = self.state(true);
        let (pen, at) = (self.pen(), self.cursor());
        // The saved cursor stays where it is on the screen, whatever the text does.
        let (saved, saved_at) = self.saved_cursor();
        let at = if self.alt_screen() {
            self.resize_alternate(cols, rows, at)
        } else {
            self.behind = None;
            self.resize_primary(cols, rows, at)
        };
        let top = margins_top(&margins, rows);
        if top.is_some() {
            self.write(&margins);
        }
        let top = top.unwrap_or(0);
        self.set_pen(&saved, saved_at, top);
        self.write(b"\x1b7");
        self.set_pen(&pen, at, top);
        if prompt {
            self.write(b"\x1b]133;B\x1b\\");
        }
        self.write(if wrap { b"" } else { b"\x1b[?7l" });
        self.write(if insert { b"\x1b[4h" } else { b"" });
    }

    /// The cursor's new place.
    fn resize_primary(&mut self, cols: u16, rows: u16, at: (usize, usize)) -> (usize, usize) {
        let (gone, screen) = self.read_screen(at).resized(cols as usize, rows as usize);
        let lines = self.lines(&gone, &screen);
        let Some(top) = self.track(0) else {
            self.resize(cols, rows);
            return screen.cursor;
        };
        self.forget_saved_cursor(at);
        self.resize(cols, rows);
        if !screen.same(&self.read_screen(at).rows) {
            self.rewrite(&top, &lines);
        }
        screen.cursor
    }

    /// Both screens. The alternate one doesn't reflow: ConPTY keeps its top
    /// rows, or those down to the cursor when that is lower.
    fn resize_alternate(&mut self, cols: u16, rows: u16, at: (usize, usize)) -> (usize, usize) {
        let old = self.size();
        // Mode 47 only switches, carrying the cursor across.
        self.write(b"\x1b[?47l");
        let (pen, saved_at) = self.saved_cursor();
        let now = self.read_screen(saved_at);
        let behind = self.behind.take().filter(|b| b.after.1 == saved_at && Screen::same(&now, &b.after.0));
        let behind = behind.or_else(|| {
            let mut source = Terminal::new(old.0, old.1, 0);
            for (y, row) in now.rows.iter().enumerate() {
                source.write(format!("\x1b[{};1H", y + 1).as_bytes());
                source.write(&self.line(row, 0));
            }
            Some(Box::new(Behind { before: now, source, top: self.track(0)?, after: Default::default() }))
        });
        self.forget_saved_cursor((0, 0));
        self.write(b"\x1b[?47h");
        let below = at.1.max(rows as usize - 1) + 1;
        if below < old.1 as usize {
            self.write(format!("\x1b[0m\x1b[{};1H\x1b[J", below + 1).as_bytes());
        }
        self.forget_saved_cursor(at);
        self.resize(cols, rows);
        self.write(b"\x1b[?47l");
        if let Some(mut behind) = behind {
            let (gone, screen) = behind.before.resized(cols as usize, rows as usize);
            if !screen.same(&self.read_screen((0, 0)).rows) {
                let lines = behind.source.lines(&gone, &screen);
                if let Some(top) = self.rewrite(&behind.top, &lines) {
                    behind.top = top;
                }
            }
            let (x, y) = behind.before.cursor;
            let saved_at = (x.min(cols as usize - 1), y.min(rows as usize - 1));
            self.set_pen(&pen, saved_at, 0);
            self.write(b"\x1b7");
            behind.after = (self.read_screen((0, 0)).rows, saved_at);
            self.behind = Some(behind);
        }
        self.write(b"\x1b[?47h");
        (at.0.min(cols as usize - 1), at.1.min(rows as usize - 1))
    }

    /// Replaces everything from `top` down with `lines`, the last of them the
    /// screen; where they now begin.
    fn rewrite(&mut self, top: &Tracked, lines: &[Vec<u8>]) -> Option<Tracked> {
        let ((cols, rows), replies) = (self.size(), self.hooks.responses.len());
        // The history dropped the row: all that is left came after it.
        let (x, y) = top.at().unwrap_or((0, 0));
        let below = u16::try_from((self.total_rows() as usize).checked_sub(y)?).ok()?;
        // Rows of the history can only be cleared from the screen: as tall as that.
        if below > rows {
            self.pull_history(true);
            self.write(format!("\x1b[{rows};1H").as_bytes());
            self.resize(cols, below);
            self.pull_history(false);
        }
        let found = self.history_rows() as usize == y;
        if found {
            self.write(format!("{PLAIN_PEN}\x1b[1;{}H\x1b[J", x + 1).as_bytes());
        }
        self.forget_saved_cursor((0, 0));
        self.resize(cols, rows);
        // Each of those resizes may have told the program a size.
        self.hooks.responses.truncate(replies);
        if !found {
            return None;
        }
        // A line that began in the history keeps its beginning there.
        self.write(if x > 0 { b"\r\n" } else { b"" });
        let first = self.history_rows() + self.cursor().1 as u32;
        let top = self.track_at(ffi::POINT_SCREEN, first);
        for line in lines {
            self.write(line);
        }
        top
    }

    /// Bytes that write these rows one after the other, ending on the last.
    fn lines(&self, gone: &[Row], screen: &Screen) -> Vec<Vec<u8>> {
        let rows: Vec<&Row> = gone.iter().chain(&screen.rows).collect();
        let line = |(i, row): (usize, &&Row)| {
            let mut out = if i == 0 || row.joins { Vec::new() } else { b"\r\n".to_vec() };
            let least = match rows.get(i + 1) {
                // Written to the end, so that the next goes on from it.
                Some(next) if next.joins => row.width(),
                _ => row.joins as usize,
            };
            out.extend(self.line(row, least));
            out
        };
        rows.iter().enumerate().map(line).collect()
    }

    /// Bytes that write one row, at least `least` columns of it, its colors
    /// read from this terminal's screen.
    fn line(&self, row: &Row, least: usize) -> Vec<u8> {
        let end = row.cells.iter().rposition(|c| c.shown).map_or(0, |at| at + 1).max(least);
        let mut out = Vec::new();
        // Cells that were next to each other there come from one selection.
        for run in row.cells[..end].chunk_by(|a, b| a.from.is_some() && b.from == a.from.map(|(x, y)| (x + 1, y))) {
            let shown = run.iter().rposition(|c| c.shown).map_or(0, |at| at + 1);
            let mut blank = run.iter().filter(|c| c.wide != Wide::Unused).count();
            // Ghostty writes nothing for a row with only colors.
            if let Some((x, y)) = run[0].from
                && run.iter().any(|c| c.shown && c.text != ' ')
                && let Some(sel) = self.select(ffi::POINT_ACTIVE, (x, y as u32), (x + shown as u16 - 1, y as u32))
            {
                let text = self.format_options(ffi::FORMAT_VT, Some(&sel), false, true, false);
                let end = text.iter().rposition(|b| !b"\r\n".contains(b)).map_or(0, |at| at + 1);
                out.extend(&text[..end]);
                out.extend(b"\x1b[0m");
                blank -= shown;
            }
            out.resize(out.len() + blank, b' ');
        }
        out
    }

    fn read_screen(&self, cursor: (usize, usize)) -> Screen {
        let (cols, rows) = self.size();
        let row = |y: u16| {
            let mut row = Row::blank(cols as usize);
            let Some(mut at) = self.grid_ref(ffi::POINT_ACTIVE, 0, y as u32) else { return row };
            let mut raw = 0u64;
            unsafe {
                ffi::ghostty_grid_ref_row(&at, &mut raw);
                ffi::ghostty_row_get(raw, ffi::ROW_WRAP, (&raw mut row.wraps).cast());
            }
            for (x, cell) in (0..cols).zip(&mut row.cells) {
                at.x = x;
                *cell = Cell { from: Some((x, y)), ..read_cell(&at) };
            }
            row
        };
        Screen { rows: (0..rows).map(row).collect(), cursor }
    }

    fn pull_history(&mut self, on: bool) {
        unsafe { ffi::ghostty_terminal_set(self.raw, ffi::OPT_RESIZE_PULL_SCROLLBACK, (&raw const on).cast()) };
    }

    fn track(&self, row: u32) -> Option<Tracked> {
        self.track_at(ffi::POINT_ACTIVE, row)
    }

    fn track_at(&self, tag: i32, row: u32) -> Option<Tracked> {
        let mut out = ptr::null_mut();
        let rc = unsafe { ffi::ghostty_terminal_grid_ref_track(self.raw, ffi::Point::new(tag, 0, row), &mut out) };
        (rc == ffi::SUCCESS && !out.is_null()).then_some(Tracked(out))
    }

    fn cursor(&self) -> (usize, usize) {
        let (mut x, mut y) = (0u16, 0u16);
        unsafe {
            ffi::ghostty_terminal_get(self.raw, ffi::DATA_CURSOR_X, (&raw mut x).cast());
            ffi::ghostty_terminal_get(self.raw, ffi::DATA_CURSOR_Y, (&raw mut y).cast());
        }
        (x as usize, y as usize)
    }

    /// The active screen's saved cursor, taken up to read it.
    fn saved_cursor(&mut self) -> (Pen, (usize, usize)) {
        self.write(b"\x1b8");
        (self.pen(), self.cursor())
    }

    /// Ghostty moves the saved cursor with the text and keeps its row: out of
    /// the way at the top. Then the cursor to `at`, not about to wrap.
    fn forget_saved_cursor(&mut self, (x, y): (usize, usize)) {
        self.write(format!("\x1b[?6l\x1b[H\x1b7\x1b[{};{}H", y + 1, x + 1).as_bytes());
    }

    fn pen(&self) -> Pen {
        Pen { state: self.state(false), origin: self.mode(MODE_ORIGIN) }
    }

    fn set_pen(&mut self, pen: &Pen, (x, y): (usize, usize), top: usize) {
        let (mode, y) = if pen.origin { ('h', y.saturating_sub(top)) } else { ('l', y) };
        self.write(PLAIN_PEN.as_bytes());
        self.write(&pen.state);
        self.write(format!("\x1b[?6{mode}\x1b[{};{}H", y + 1, x + 1).as_bytes());
    }

    /// Bytes that set the scroll region, or the pen.
    fn state(&self, region: bool) -> Vec<u8> {
        let Some(sel) = self.select(ffi::POINT_ACTIVE, (0, 0), (0, 0)) else { return Vec::new() };
        let extra = |on: bool| ffi::TerminalExtra {
            size: size_of::<ffi::TerminalExtra>(),
            scrolling_region: on && region,
            screen: ffi::ScreenExtra {
                size: size_of::<ffi::ScreenExtra>(),
                style: on && !region,
                hyperlink: on && !region,
                protection: on && !region,
                charsets: on && !region,
                ..Default::default()
            },
            ..Default::default()
        };
        let format = |on| self.format_extra(ffi::FORMAT_VT, Some(&sel), extra(on), false, false);
        // They follow the text, which is a must.
        format(true).split_off(format(false).len())
    }
}

/// The scroll region's first row, if the region still is one on a screen this
/// tall: ConPTY keeps it, and drops it once its top has no row below it.
fn margins_top(margins: &[u8], rows: u16) -> Option<usize> {
    let (region, _) = std::str::from_utf8(margins).ok()?.strip_prefix("\x1b[")?.split_once('r')?;
    let top: usize = region.split_once(';')?.0.parse().ok()?;
    (top < rows as usize).then(|| top - 1)
}

fn read_cell(at: &ffi::GridRef) -> Cell {
    let (mut raw, mut text, mut tag, mut wide, mut styled) = (0u64, 0u32, 0i32, 0i32, false);
    unsafe {
        ffi::ghostty_grid_ref_cell(at, &mut raw);
        ffi::ghostty_cell_get(raw, ffi::CELL_CODEPOINT, (&raw mut text).cast());
        ffi::ghostty_cell_get(raw, ffi::CELL_CONTENT_TAG, (&raw mut tag).cast());
        ffi::ghostty_cell_get(raw, ffi::CELL_WIDE, (&raw mut wide).cast());
        ffi::ghostty_cell_get(raw, ffi::CELL_HAS_STYLING, (&raw mut styled).cast());
    }
    let wide = [Wide::Narrow, Wide::Lead, Wide::Tail, Wide::Unused].get(wide as usize).copied().unwrap_or_default();
    Cell {
        text: char::from_u32(text).filter(|c| *c != '\0').unwrap_or(' '),
        wide,
        // Tags 2 and 3: no text, a background color.
        shown: text != 0 || tag >= 2 || styled || wide == Wide::Tail,
        from: None,
    }
}
