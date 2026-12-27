//! What ConPTY's own reflow gives (TextBuffer::Reflow); tests/windows_resize.rs
//! in herdr-core checks the same against the ConPTY we ship.
use super::*;

/// The screen's rows without trailing blanks, and the cursor.
fn shown(t: &Terminal) -> (Vec<String>, (usize, usize)) {
    let mut rows: Vec<String> = t.screen_rows().iter().map(|r| r.trim_end().to_string()).collect();
    while rows.last().is_some_and(|r| r.is_empty()) {
        rows.pop();
    }
    (rows, t.cursor())
}

fn after(cols: u16, rows: u16, bytes: &str, sizes: &[(u16, u16)]) -> Terminal {
    let mut t = Terminal::new(cols, rows, 1 << 20);
    t.write(bytes.as_bytes());
    for (cols, rows) in sizes {
        t.resize_console(*cols, *rows);
    }
    t
}

fn lines(n: std::ops::Range<usize>) -> String {
    n.map(|i| format!("line {i}\r\n")).collect()
}

/// Every line once and in order, wherever it is.
fn whole(t: &Terminal, n: usize) {
    let text = t.plain_text();
    let found: Vec<&str> = text.lines().map(str::trim_end).filter(|l| l.starts_with("line ")).collect();
    let want: Vec<String> = (0..n).map(|i| format!("line {i}")).collect();
    assert_eq!(found, want);
}

#[test]
fn a_taller_screen_gets_blank_rows_not_its_history() {
    // 20 lines and a prompt on 12 rows: 9 lines are history.
    let text = lines(0..20) + "PS> ";
    let want: Vec<String> = (9..20).map(|i| format!("line {i}")).chain(["PS>".into()]).collect();
    for (cols, rows) in [(46, 40), (140, 40), (200, 40), (140, 13)] {
        let mut t = after(140, 12, &text, &[(cols, rows)]);
        assert_eq!(shown(&t), (want.clone(), (4, 11)), "{cols}x{rows}");
        t.write(b"typed");
        assert_eq!(shown(&t).0[11], "PS> typed");
        whole(&t, 20);
    }
}

#[test]
fn rows_that_no_longer_fit_leave_at_the_top() {
    // 46 columns: each line takes two rows, and only the last fit.
    let line = |i: usize| format!("{i:02}{}", "x".repeat(58));
    let text: String = (0..20).map(|i| line(i) + "\r\n").collect::<String>() + "PS> ";
    let t = after(140, 12, &text, &[(46, 10)]);
    let (rows, cursor) = shown(&t);
    // 11 lines and the prompt were on the screen: 23 rows now, the last 10 stay.
    assert_eq!((rows[0].len(), &rows[1][..2], rows[9].as_str()), (14, "16", "PS>"));
    assert_eq!(cursor, (4, 9));
    assert_eq!(t.plain_text().lines().filter(|l| l.len() == 60).count(), 20);
    // And back: what left stays in the history.
    let t = after(140, 12, &text, &[(46, 10), (140, 12)]);
    let (rows, cursor) = shown(&t);
    assert_eq!((rows.len(), cursor), (6, (4, 5)));
    assert_eq!(rows[0], "x".repeat(14), "the rest of a line that began in the history");
    assert_eq!(rows[1], line(16));
}

#[test]
fn a_line_that_began_in_the_history_is_only_its_rest_on_the_screen() {
    // 100 columns on 40: rows a, b, c, of which b and c are on the screen.
    let text = format!("{}{}{}\r\nPS> ", "a".repeat(40), "b".repeat(40), "c".repeat(20));
    for (cols, want) in
        [(60, vec!["b".repeat(40) + &"c".repeat(20)]), (50, vec!["b".repeat(40) + &"c".repeat(10), "c".repeat(10)])]
    {
        let mut t = after(40, 3, &text, &[(cols, 3)]);
        let (rows, cursor) = shown(&t);
        assert_eq!((&rows[..want.len()], cursor), (&want[..], (4, want.len())), "{cols}");
        t.write(b"typed");
        assert_eq!(shown(&t).0[want.len()], "PS> typed");
        let all: String = t.plain_text().split_whitespace().collect();
        assert_eq!(all, text.split_whitespace().collect::<String>() + "typed");
    }
}

#[test]
fn trailing_spaces_take_no_rows() {
    // Tables padded to the width of the screen, colored too.
    let row = |i: usize| format!("{:<100}\r\n\x1b[44m{:<100}\x1b[0m\r\n", format!("row {i}"), "blue");
    let mut t = after(100, 10, &((0..3).map(row).collect::<String>() + "PS> "), &[(30, 10)]);
    let want = ["row 0", "blue", "row 1", "blue", "row 2", "blue", "PS>"].map(String::from);
    assert_eq!(shown(&t), (want.to_vec(), (4, 6)));
    t.write(b"typed");
    assert_eq!(shown(&t).0[6], "PS> typed");
    let paint = String::from_utf8(t.paint(0)).unwrap();
    assert!(paint.contains(&format!("\x1b[0m\x1b[48;5;4mblue{}", " ".repeat(26))), "its color stays: {paint:?}");
    assert!(!paint.contains(&format!("\x1b[48;5;4m{}", "typed")));
}

#[test]
fn blanks_before_the_cursor_go_with_it() {
    // The prompt is as wide as the screen gets: its cursor goes to the next row.
    let t = after(80, 5, "0123456789", &[(10, 5)]);
    assert_eq!(shown(&t), (vec!["0123456789".into()], (0, 1)));
    let t = after(80, 5, "0123456789", &[(10, 5), (80, 5)]);
    assert_eq!(shown(&t), (vec!["0123456789".into()], (10, 0)));
    // On an empty line, below all text.
    let t = after(80, 5, "one\x1b[4;30H", &[(20, 5)]);
    assert_eq!(shown(&t), (vec!["one".into()], (9, 4)));
}

#[test]
fn a_row_as_wide_as_the_screen_ends_there() {
    // About to wrap: ConPTY's cursor is on the last character, and stays there.
    let t = after(10, 4, "0123456789", &[(20, 4)]);
    assert_eq!(shown(&t), (vec!["0123456789".into()], (9, 0)));
    // Full rows that end their lines don't join.
    let t = after(10, 4, "0123456789\r\n0123456789\r\n", &[(20, 4)]);
    assert_eq!(shown(&t), (vec!["0123456789".into(); 2], (0, 2)));
    // One that goes on does.
    let t = after(10, 4, "0123456789abc\r\n", &[(20, 4)]);
    assert_eq!(shown(&t), (vec!["0123456789abc".into()], (0, 1)));
}

#[test]
fn wide_characters_are_not_split() {
    let mut t = after(20, 4, "中文中文中\r\n> ", &[(7, 4)]);
    assert_eq!(shown(&t), (vec!["中文中".into(), "文中".into(), ">".into()], (2, 2)));
    t.write("字".as_bytes());
    // The blank at the end of a row that wrapped is not part of the line.
    t.resize_console(20, 4);
    assert_eq!(shown(&t), (vec!["中文中文中".into(), "> 字".into()], (4, 1)));
}

#[test]
fn text_below_the_cursor_that_no_longer_fits_is_lost() {
    // A list under the line being edited: the cursor's row stays on the screen.
    let below: String = (0..5).map(|i| format!("\r\n{i}{}", "x".repeat(18))).collect();
    let mut t = after(20, 6, &format!("edit{below}\x1b[1;5H"), &[(10, 4)]);
    // It goes to the bottom, as ConPTY has it.
    assert_eq!(shown(&t), (vec!["1xxxxxxxxx".into(), "x".repeat(9), "2xxxxxxxxx".into(), "edit".into()], (4, 3)));
    t.write(b"or");
    assert_eq!(shown(&t).0[3], "editor");
}

#[test]
fn rows_ending_up_out_of_order_do_not_join() {
    let line = |i: usize| format!("line {i} of what a program wrote\r\n");
    let text = (0..9).map(line).collect::<String>() + "\x1b[3;5H";
    let mut t = after(100, 12, &text, &[(20, 3)]);
    let want = ["gram wrote", "line 3 of what a pro", "line 2 of what a pro"].map(String::from);
    assert_eq!(shown(&t), (want.to_vec(), (4, 2)));
    // The second row was cut in a line: ConPTY takes the next for its rest.
    t.resize_console(100, 12);
    let want = ["gram wrote", "line 3 of what a proline 2 of what a pro"].map(String::from);
    assert_eq!(shown(&t), (want.to_vec(), (24, 1)));
}

#[test]
fn a_cleared_screen_stays_cleared() {
    for clear in ["\x1b[H\x1b[2J", "\x1b[2J\x1b[H", "\x1b[H\x1b[J"] {
        let t = after(80, 10, &(lines(0..30) + clear + "PS> "), &[(40, 30), (80, 12)]);
        assert_eq!(shown(&t), (vec!["PS>".into()], (4, 0)));
    }
}

#[test]
fn dragging_a_window_edge_keeps_every_line_once() {
    let mut t = after(100, 30, &lines(0..300), &[]);
    let sizes = (0..60).map(|i| (100 - i, 30 - i / 3)).chain((0..60).map(|i| (41 + i * 2, 11 + i)));
    for (i, (cols, rows)) in sizes.enumerate() {
        t.resize_console(cols, rows);
        t.write(format!("line {}\r\n", 300 + i).as_bytes());
        t.resize_console(cols, rows);
    }
    whole(&t, 420);
}

#[test]
fn what_the_program_set_outlives_the_resize() {
    let text = format!("{:<60}\r\n", "padded").repeat(3);
    let before = "\x1b[2;7H\x1b[31m\x1b(0\x1b7\x1b[1;32m\x1b(B\x1b[?7l\x1b[4h\x1b[2;4r\x1b[?6h\x1b[2;3H";
    let mut t = after(60, 6, &(text + before), &[(30, 5)]);
    assert!(!t.mode(MODE_WRAP) && t.mode(MODE_INSERT) && t.mode(MODE_ORIGIN));
    assert_eq!(t.cursor(), (2, 2));
    assert_eq!(margins_top(&t.state(true), 5), Some(1));
    t.write(b"\x1b[?6l\x1b[?7h\x1b[4l\x1b[5;1Hnow\x1b8q");
    let paint = String::from_utf8(t.paint(0)).unwrap();
    assert!(paint.contains("\x1b[0m\x1b[1m\x1b[38;5;2mnow"), "{paint:?}");
    // The saved cursor stays where it was on the screen, with its colors.
    assert!(paint.contains("\x1b[0m\x1b[38;5;1m─") && t.cursor() == (7, 1), "{paint:?}");
    // The region goes once its top has no row below it.
    let t = after(60, 6, "\x1b[4;6r", &[(60, 4), (60, 6)]);
    assert_eq!(margins_top(&t.state(true), 6), None);
}

#[test]
fn combined_characters_survive_being_rewritten() {
    let t = after(80, 6, &format!("{:<80}\r\nword e\u{301} 👩‍👩‍👧 end\r\n", "padded"), &[(8, 6)]);
    assert_eq!(shown(&t).0, ["padded", "word e\u{301}", "👩‍👩‍👧 end"].map(String::from));
}

#[test]
fn a_prompt_its_shell_marked_is_kept() {
    let prompt = "\x1b]133;A\x1b\\PS> \x1b]133;B\x1b\\";
    let mut t = after(80, 4, &(lines(0..8) + prompt), &[(40, 10)]);
    assert_eq!(shown(&t).0[3], "PS>");
    t.write(b"typed");
    t.resize_console(80, 12);
    assert_eq!(shown(&t).0[3], "PS> typed");
}

#[test]
fn nothing_is_written_into_an_unfinished_sequence() {
    let mut t = after(80, 6, &(lines(0..20) + "\x1b[3"), &[(80, 12)]);
    t.write(b"1mred");
    assert_eq!(shown(&t).0[5], "red");
    whole(&t, 20);
}

#[test]
fn programs_hear_one_size() {
    let mut t = after(40, 6, &(lines(0..20) + &format!("{:<40}", "padded") + "\x1b[?2048h"), &[]);
    t.take_responses();
    t.resize_console(20, 12);
    assert_eq!(t.take_responses(), b"\x1b[48;12;20;240;200t");
}

#[test]
fn the_alternate_screen_keeps_its_top_or_the_cursors_row() {
    let full: String = (1..=10).map(|y| format!("\x1b[{y};1Hrow {y}")).collect();
    for (cursor, first) in [(1, 1), (4, 1), (7, 4), (10, 7)] {
        let t = after(40, 10, &format!("\x1b[?1049h{full}\x1b[{cursor};2H"), &[(20, 4)]);
        let want: Vec<String> = (first..first + 4).map(|y| format!("row {y}")).collect();
        assert_eq!(shown(&t), (want, (1, cursor - first)), "cursor on row {cursor}");
        assert!(t.alt_screen());
    }
    // Taller: blank rows at the bottom.
    let t = after(40, 10, &format!("\x1b[?1049h{full}"), &[(60, 20)]);
    assert_eq!((shown(&t).0.len(), shown(&t).0[0].as_str()), (10, "row 1"));
}

#[test]
fn the_screen_behind_a_full_screen_program_is_resized_once() {
    let text = lines(0..30) + "PS> vim";
    let start = after(80, 10, &text, &[]);
    let program = "\x1b[?1049h\x1b[Hediting";
    // There and back again: as if nothing had happened.
    let mut t = after(80, 10, &format!("{text}{program}"), &[(5, 20), (30, 4), (80, 10)]);
    assert_eq!(shown(&t).0, ["editi"], "its own screen doesn't reflow");
    let hidden = Terminal::restore(&t.snapshot().unwrap(), 1 << 20).map(|mut t| {
        t.write(b"\x1b[?1049l");
        shown(&t)
    });
    assert_eq!(hidden, Some(shown(&start)), "a viewer that attaches gets the same");
    t.write(b"\x1b[?1049l");
    assert_eq!(shown(&t), shown(&start));
    whole(&t, 30);
    // Its cursor is the one saved on the way in, whatever the text did.
    let mut t = after(80, 10, &format!("{text}{program}"), &[(5, 20), (4, 4)]);
    t.write(b"\x1b[?1049l");
    assert_eq!((shown(&t).0, t.cursor()), (["line", " 29", "PS>", "vim"].map(String::from).to_vec(), (3, 3)));
}

#[test]
fn a_second_program_starts_from_the_screen_the_first_left() {
    let mut t = after(80, 10, &(lines(0..30) + "\x1b[?1049h"), &[(80, 5)]);
    t.write(b"\x1b[?1049lnew\r\n\x1b[?1049h");
    t.resize_console(80, 10);
    t.write(b"\x1b[?1049l");
    assert_eq!(shown(&t).0, ["line 27", "line 28", "line 29", "new"]);
}

/// Random screens and sizes: the terminal ends up as the reflow says, its
/// history is whole, and what is written next lands at the cursor.
#[test]
fn random_screens_match_the_reflow() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 33) as usize % n
    };
    let mut rewritten = 0;
    for case in 0..1500 {
        let (cols, rows) = (2 + next(30), 1 + next(10));
        let mut t = Terminal::new(cols as u16, rows as u16, 1 << 20);
        let mut number = 0;
        for _ in 0..next(12) {
            for _ in 0..next(4 * cols) {
                number += 1;
                t.write(
                    match next(9) {
                        0 | 1 => " ".to_string(),
                        2 => "中".to_string(),
                        3 => format!("\x1b[4{}m", next(8)),
                        4 => "\x1b[0m".to_string(),
                        _ => char::from(b'a' + (number % 26) as u8).to_string(),
                    }
                    .as_bytes(),
                );
            }
            t.write([&b"\r\n"[..], b"\x1b[0m\r\n", b"\r\n\r\n", b"\x1b[K"][next(4)]);
        }
        if next(3) == 0 {
            t.write(format!("\x1b[{};{}H", 1 + next(rows), 1 + next(cols)).as_bytes());
        }
        for _ in 0..1 + next(3) {
            let (cols, rows) = (2 + next(40), 1 + next(14));
            let before = t.read_screen(t.cursor());
            let text = |t: &Terminal| t.plain_text().split_whitespace().collect::<String>();
            let old = text(&t);
            let (gone, mut want) = before.resized(cols, rows);
            let count = |rows: &[Row]| rows.iter().flat_map(|r| &r.cells).filter(|c| c.text != ' ').count();
            let cut = want.rows.last().is_some_and(|r| r.wraps);
            let lost = cut || count(&gone) + count(&want.rows) < count(&before.rows);
            let mut native = Terminal::restore(&t.snapshot().unwrap(), 1 << 20).unwrap();
            native.pull_history(false);
            native.resize(cols as u16, rows as u16);
            rewritten += !want.same(&native.read_screen((0, 0)).rows) as usize;
            t.resize_console(cols as u16, rows as u16);
            let mut got = t.read_screen(t.cursor());
            // Where rows were lost, the last one may go on in ConPTY; ours can't say so.
            for row in [&mut want.rows, &mut got.rows].into_iter().filter_map(|r| r.last_mut()) {
                row.wraps = false;
                row.cells.iter_mut().filter(|c| c.wide == Wide::Unused).for_each(|c| *c = BLANK);
            }
            let see = |rows: &[Row]| {
                let line = |r: &Row| {
                    let text: String = r.cells.iter().filter(|c| c.wide != Wide::Tail).map(|c| c.text).collect();
                    format!("{text:?} {} {}\n", r.wraps, r.joins)
                };
                rows.iter().map(line).collect::<String>()
            };
            assert!(
                want.same(&got.rows),
                "case {case} {cols}x{rows}\nfrom\n{}gone\n{}want\n{}got\n{}",
                see(&before.rows),
                see(&gone),
                see(&want.rows),
                see(&got.rows)
            );
            if (before.cols(), before.rows.len()) != (cols, rows) {
                assert_eq!(got.cursor, want.cursor, "case {case}");
            }
            if lost {
                break; // Only what the cursor's row pushed out below it.
            }
            assert_eq!(text(&t), old, "case {case}");
        }
    }
    assert!(rewritten > 100, "{rewritten}");
}
