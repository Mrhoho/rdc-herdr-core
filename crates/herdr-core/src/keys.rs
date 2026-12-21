//! Key names (`enter`, `up`, `ctrl+c`, `alt+x`, `f5`, `a`) → the bytes a real
//! terminal would send, using the modes the program set. On a Windows host a
//! terminal whose program asked for win32-input-mode (DEC 9001; ConPTY asks
//! at start) gets key events in that form unless the program asked for kitty
//! keys: ConPTY holds a lone ESC back and reads VT bytes as other keys
//! (Ctrl+Space as Ctrl+Shift+2). Text (a printable character, Shift or not)
//! stays UTF-8. Elsewhere the request does not change keys: a terminal that
//! ran ssh into a Windows machine, or printed a log of one, saw it too.

use crate::rpc::RpcError;
use ghostty_vt::Terminal as Screen;

/// GhosttyKey values (vendor/ghostty key/event.h), checked by the tests below.
fn key_code(name: &str) -> Option<(i32, char)> {
    let c = name.chars().next()?;
    let single = name.chars().count() == 1;
    Some(match name {
        _ if single && c.is_ascii_lowercase() => (20 + (c as i32 - 'a' as i32), c),
        _ if single && c.is_ascii_digit() => (6 + (c as i32 - '0' as i32), c),
        "`" => (1, '`'),
        "\\" | "backslash" => (2, '\\'),
        "[" => (3, '['),
        "]" => (4, ']'),
        "," => (5, ','),
        "=" => (16, '='),
        "-" => (46, '-'),
        "." => (47, '.'),
        "'" => (48, '\''),
        ";" => (49, ';'),
        "/" => (50, '/'),
        "backspace" => (53, '\0'),
        "enter" | "return" => (58, '\0'),
        "space" => (63, ' '),
        "tab" => (64, '\0'),
        "delete" | "del" => (68, '\0'),
        "end" => (69, '\0'),
        "home" => (71, '\0'),
        "insert" => (72, '\0'),
        "pagedown" | "pgdn" => (73, '\0'),
        "pageup" | "pgup" => (74, '\0'),
        "down" => (75, '\0'),
        "left" => (76, '\0'),
        "right" => (77, '\0'),
        "up" => (78, '\0'),
        "esc" | "escape" => (120, '\0'),
        _ => {
            let n: i32 = name.strip_prefix('f')?.parse().ok().filter(|n| (1..=12).contains(n))?;
            (120 + n, '\0')
        }
    })
}

/// A key's Windows virtual-key code and scan code (a US layout), whether it
/// is an extended key, and the character it types (`\0`: none).
fn win32_key(name: &str) -> Option<(u16, u16, bool, char)> {
    const LETTERS: [u16; 26] =
        [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    let c = name.chars().next()?;
    let single = name.chars().count() == 1;
    Some(match name {
        _ if single && c.is_ascii_lowercase() => {
            (c.to_ascii_uppercase() as u16, LETTERS[c as usize - 'a' as usize], false, c)
        }
        _ if single && c.is_ascii_digit() => {
            (c as u16, if c == '0' { 11 } else { c as u16 - '0' as u16 + 1 }, false, c)
        }
        "`" => (0xc0, 41, false, '`'),
        "-" => (0xbd, 12, false, '-'),
        "=" => (0xbb, 13, false, '='),
        "[" => (0xdb, 26, false, '['),
        "]" => (0xdd, 27, false, ']'),
        "\\" | "backslash" => (0xdc, 43, false, '\\'),
        ";" => (0xba, 39, false, ';'),
        "'" => (0xde, 40, false, '\''),
        "," => (0xbc, 51, false, ','),
        "." => (0xbe, 52, false, '.'),
        "/" => (0xbf, 53, false, '/'),
        "space" => (0x20, 57, false, ' '),
        "backspace" => (0x08, 14, false, '\u{8}'),
        "tab" => (0x09, 15, false, '\t'),
        "enter" | "return" => (0x0d, 28, false, '\r'),
        "esc" | "escape" => (0x1b, 1, false, '\u{1b}'),
        "pageup" | "pgup" => (0x21, 73, true, '\0'),
        "pagedown" | "pgdn" => (0x22, 81, true, '\0'),
        "end" => (0x23, 79, true, '\0'),
        "home" => (0x24, 71, true, '\0'),
        "left" => (0x25, 75, true, '\0'),
        "up" => (0x26, 72, true, '\0'),
        "right" => (0x27, 77, true, '\0'),
        "down" => (0x28, 80, true, '\0'),
        "insert" => (0x2d, 82, true, '\0'),
        "delete" | "del" => (0x2e, 83, true, '\0'),
        _ => {
            let n: u16 = name.strip_prefix('f')?.parse().ok().filter(|n| (1..=12).contains(n))?;
            (0x6f + n, if n <= 10 { 58 + n } else { 76 + n }, false, '\0')
        }
    })
}

/// The character a key types on a US layout with Shift and Ctrl as given
/// (Alt adds none: a Windows terminal reports the key and the Alt state), as
/// Windows' `ToUnicode` gives it, `\0` for none. Two keys are as a Windows
/// program was measured to read them correctly: Ctrl+Space types NUL and
/// Ctrl+/ types 0x1f, what a VT terminal sends for them. With Ctrl and Alt
/// both held, the Ctrl character is not yet checked against Windows (US
/// layouts take Ctrl+Alt as AltGr; real terminals may send none).
fn win32_char(base: char, shift: bool, ctrl: bool) -> char {
    const SHIFTED: [(char, char); 21] = [
        ('1', '!'),
        ('2', '@'),
        ('3', '#'),
        ('4', '$'),
        ('5', '%'),
        ('6', '^'),
        ('7', '&'),
        ('8', '*'),
        ('9', '('),
        ('0', ')'),
        ('`', '~'),
        ('-', '_'),
        ('=', '+'),
        ('[', '{'),
        (']', '}'),
        ('\\', '|'),
        (';', ':'),
        ('\'', '"'),
        (',', '<'),
        ('.', '>'),
        ('/', '?'),
    ];
    let shifted = |c: char| SHIFTED.iter().find(|(k, _)| *k == c).map_or(c, |(_, s)| *s);
    // Windows' US layout: what Ctrl alone gives, and Ctrl+Shift (6 and -);
    // Ctrl+/ as measured.
    match (base, ctrl) {
        ('a'..='z', true) => (base as u8 & 0x1f) as char,
        ('a'..='z', false) if shift => base.to_ascii_uppercase(),
        ('6', true) if shift => '\u{1e}',
        ('-' | '/', true) if shift => '\u{1f}',
        ('/', true) => '\u{1f}',
        (_, true) if shift => '\0',
        ('\r', true) => '\n',
        ('\u{8}', true) => '\u{7f}',
        ('[' | '\u{1b}', true) => '\u{1b}',
        ('\\', true) => '\u{1c}',
        (']', true) => '\u{1d}',
        (_, true) => '\0',
        (c, false) if shift && c.is_ascii_graphic() => shifted(c),
        (c, false) => c,
    }
}

/// `CSI Vk;Sc;Uc;Kd;Cs;Rc _`, pressed then released, for a named key or a
/// key with Ctrl or Alt; None for text and for keys it has no event for.
fn win32_encode(name: &str, mods: u16) -> Option<Vec<u8>> {
    let (vk, sc, extended, base) = win32_key(name)?;
    let (shift, ctrl, alt) = (mods & 1 != 0, mods & 2 != 0, mods & 4 != 0);
    if mods & 8 != 0 || (base >= ' ' && !ctrl && !alt) {
        return None;
    }
    let uc = win32_char(base, shift, ctrl) as u32;
    // SHIFT_PRESSED, LEFT_CTRL_PRESSED, LEFT_ALT_PRESSED, ENHANCED_KEY.
    let state = 0x10 * u32::from(shift) + 0x8 * u32::from(ctrl) + 0x2 * u32::from(alt) + 0x100 * u32::from(extended);
    Some(format!("\x1b[{vk};{sc};{uc};1;{state};1_\x1b[{vk};{sc};{uc};0;{state};1_").into_bytes())
}

/// Encodes one key name like `ctrl+shift+tab` for this screen; `win32_input`:
/// win32 key events (`Terminal::win32_keys`).
pub fn encode(screen: &Screen, win32_input: bool, spec: &str) -> Result<Vec<u8>, RpcError> {
    let bad = || RpcError::invalid_params(format!("unknown key {spec:?} (try enter, esc, up, ctrl+c, alt+x, f5, a)"));
    let lower = spec.to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('+').collect();
    // `ctrl++` style ends in an empty part for the plus key itself; we don't support it.
    let name = parts.pop().filter(|n| !n.is_empty()).ok_or_else(bad)?;
    let mut mods = 0u16;
    for m in parts {
        mods |= match m {
            "shift" => 1,
            "ctrl" | "control" => 2,
            "alt" | "meta" | "opt" => 4,
            "super" | "cmd" => 8,
            _ => return Err(bad()),
        };
    }
    let (code, ch) = key_code(name).ok_or_else(bad)?;
    // Kitty keys first: a program that asked for them reads them, on Windows too.
    if win32_input
        && screen.kitty_flags() == 0
        && let Some(bytes) = win32_encode(name, mods)
    {
        return Ok(bytes);
    }
    let text = match ch {
        '\0' => String::new(),
        c if mods & 1 != 0 => c.to_ascii_uppercase().to_string(),
        c => c.to_string(),
    };
    let bytes = screen.encode_key(code, mods, if mods & 6 != 0 { "" } else { &text }, ch as u32);
    if bytes.is_empty() { Err(bad()) } else { Ok(bytes) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(screen: &Screen, names: &[&str]) -> Vec<String> {
        names.iter().map(|n| String::from_utf8_lossy(&encode(screen, false, n).unwrap()).into_owned()).collect()
    }

    #[test]
    fn names_encode_like_a_real_terminal_in_the_programs_modes() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        assert_eq!(
            keys(
                &screen,
                &["enter", "esc", "tab", "backspace", "a", "shift+a", "7", "ctrl+c", "alt+x", "up", "f1", "space"]
            ),
            ["\r", "\x1b", "\t", "\x7f", "a", "A", "7", "\x03", "\x1bx", "\x1b[A", "\x1bOP", " "]
        );
        // Application cursor keys (vim, less) change what arrows send.
        screen.write(b"\x1b[?1h");
        assert_eq!(keys(&screen, &["up", "left"]), ["\x1bOA", "\x1bOD"]);
        // A program that asked for the kitty keyboard gets kitty encodings.
        screen.write(b"\x1b[>1u");
        assert_eq!(keys(&screen, &["esc", "ctrl+backslash"]), ["\x1b[27u", "\x1b[92;5u"]);
        for bad in ["hello", "hyper+x", "f13", "ctrl+", ""] {
            assert!(encode(&screen, false, bad).is_err(), "{bad}");
        }
    }

    /// The shared vectors (`keys_win32_vectors.json`, which the Nearshell App
    /// copies): each key name's bytes on a win32-input-mode terminal.
    #[test]
    fn a_win32_input_terminal_gets_the_shared_vectors() {
        let screen = Screen::new(80, 24, 1 << 20);
        let doc: serde_json::Value = serde_json::from_str(include_str!("keys_win32_vectors.json")).unwrap();
        let rows = doc["keys"].as_array().unwrap();
        for row in rows {
            let key = row["key"].as_str().unwrap();
            let got = String::from_utf8(encode(&screen, true, key).unwrap()).unwrap();
            assert_eq!(got, row["bytes"].as_str().unwrap(), "{key}");
        }
        // Every named key, and Ctrl and Alt with every letter and digit.
        let has = |key: &str| rows.iter().any(|r| r["key"] == key);
        let named = ["enter", "esc", "tab", "backspace", "up", "down", "left", "right", "home", "end"];
        for key in named.iter().chain(&["insert", "delete", "pageup", "pagedown", "f1", "f12"]) {
            assert!(has(key) && has(&format!("shift+{key}")) && has(&format!("ctrl+{key}")), "{key}");
        }
        for c in ('a'..='z').chain('0'..='9') {
            assert!(has(&format!("ctrl+{c}")) && has(&format!("alt+{c}")), "{c}");
        }
        // The keys a Windows program was measured reading right.
        assert!(rows.iter().filter(|r| r["measured"] == true).count() >= 20);
    }

    /// The vectors no program was measured on, against this machine's US
    /// layout: the scan code Windows maps the key to, and the character its
    /// ToUnicode gives with the vector's Shift and Ctrl (Alt adds none, so it
    /// is not held: keys with Ctrl and Alt both are checked as Ctrl alone,
    /// what Windows gives with both is not yet checked).
    #[cfg(windows)]
    #[test]
    fn the_unmeasured_vectors_match_what_windows_maps_their_keys_to() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{LoadKeyboardLayoutW, MapVirtualKeyExW, ToUnicodeEx};
        let us: Vec<u16> = "00000409\0".encode_utf16().collect();
        let layout = unsafe { LoadKeyboardLayoutW(us.as_ptr(), 0) };
        assert!(!layout.is_null());
        let doc: serde_json::Value = serde_json::from_str(include_str!("keys_win32_vectors.json")).unwrap();
        let mut wrong = Vec::new();
        for row in doc["keys"].as_array().unwrap() {
            let bytes = row["bytes"].as_str().unwrap();
            if row["measured"] == true || row["text"] == true {
                continue;
            }
            let fields: Vec<u32> = bytes[2..bytes.find('_').unwrap()].split(';').map(|f| f.parse().unwrap()).collect();
            let (vk, sc, uc, state) = (fields[0], fields[1], fields[2], fields[4]);
            let mapped = unsafe { MapVirtualKeyExW(vk, 0, layout) };
            let mut keys = [0u8; 256];
            for (held, codes) in [(0x10, [0x10, 0xa0]), (0x8, [0x11, 0xa2])] {
                if state & held != 0 {
                    codes.iter().for_each(|&c| keys[c] = 0x80);
                }
            }
            let mut out = [0u16; 8];
            // Flag 4: leave the keyboard's dead-key state alone.
            let n = unsafe { ToUnicodeEx(vk, sc, keys.as_ptr(), out.as_mut_ptr(), 8, 4, layout) };
            let char = if n == 1 { out[0] as u32 } else { 0 };
            if mapped != sc || char != uc {
                wrong.push(format!("{}: sc {sc} (windows {mapped}), uc {uc} (windows {char} from {n})", row["key"]));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn kitty_keys_win_and_text_stays_text_on_a_win32_input_terminal() {
        let mut screen = Screen::new(80, 24, 1 << 20);
        let w32 = |screen: &Screen, key: &str| String::from_utf8(encode(screen, true, key).unwrap()).unwrap();
        assert_eq!(w32(&screen, "esc"), "\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_");
        for (key, text) in [("a", "a"), ("shift+a", "A"), ("7", "7"), ("space", " "), ("/", "/")] {
            assert_eq!(w32(&screen, key), text, "{key}");
        }
        // No event for the Windows key: the VT bytes, as before.
        assert_eq!(encode(&screen, true, "super+x").ok(), encode(&screen, false, "super+x").ok());
        screen.write(b"\x1b[>1u");
        assert_eq!(w32(&screen, "esc"), "\x1b[27u");
        assert_eq!(w32(&screen, "shift+enter"), "\x1b[13;2u");
    }
}
