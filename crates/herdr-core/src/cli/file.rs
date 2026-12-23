//! `hc file …`: list folders here; read, write and edit files here or on a machine.

use super::*;
use crate::api::{Edit, FileAt, FileEditParams, FileListParams, FileReadParams, FileResolveParams, FileWriteParams};
use crate::branding::COMMAND as CLI_NAME;

#[derive(Subcommand)]
pub(super) enum FileCmd {
    /// List a folder, a page of at most 200 at a time.
    Ls(FileListParams),
    /// Say what each path is, if anything is there: its kind, size and absolute path.
    Stat(FileResolveParams),
    /// Print a text file, or lines of it (--offset, --limit).
    Read(FileReadParams),
    /// Write what is piped in as the file, making missing folders.
    Write(FileWriteParams),
    /// Replace exact text found once (--old X --new Y, repeatable); all or none.
    Edit(FileEditParams),
}

/// What is piped into hc, at most `max` bytes.
pub(super) fn piped(max: usize) -> Result<Vec<u8>, RpcError> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(RpcError::new("usage", "nothing piped in", format!("pipe it in: {CLI_NAME} ... < file")));
    }
    let mut bytes = Vec::new();
    stdin.lock().take(max as u64 + 1).read_to_end(&mut bytes).map_err(|e| RpcError::internal(e.to_string()))?;
    if bytes.len() > max {
        return Err(RpcError::invalid_params(format!("at most {} MB piped in", max >> 20)));
    }
    Ok(bytes)
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn size(f: &Value) -> String {
    f["size"].as_u64().map(|n| n.to_string()).unwrap_or_default()
}

/// `name` on one line, whatever is in it: a line break, an escape sequence.
fn shown(name: &str) -> String {
    name.chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect()
}

/// One entry of a folder: its kind, its size, its name.
fn row(e: &Value) -> String {
    let slash = if e["kind"] == "dir" || e["target"] == "dir" { "/" } else { "" };
    format!("{:<8}{:>12}  {}{slash}", text(&e["kind"]), size(e), shown(text(&e["name"])))
}

/// The caller's folder for a path here (the core's may be elsewhere).
fn here_unless_on(at: &mut FileAt) {
    if at.on.is_none() && on_this_machine() {
        at.cwd = from_here(at.cwd.take());
    }
}

pub(super) fn file(
    action: FileCmd,
    asked: bool,
    call: impl Fn(&str, Value) -> Result<Value, RpcError>,
) -> Result<Option<Out>, RpcError> {
    Ok(Some(match action {
        FileCmd::Ls(mut p) => {
            if on_this_machine() {
                p.cwd = from_here(p.cwd.take());
            }
            let r = call("file.list", to(&p))?;
            let mut lines: Vec<String> = r["entries"].as_array().into_iter().flatten().map(row).collect();
            if let Some(next) = r["next"].as_str() {
                lines.push(format!("more: --after {next}"));
            }
            if r["truncated"] == true {
                lines.push("not all of it: the folder is too big, or stopped being readable".into());
            }
            Out { json: r, human: lines.join("\n") }
        }
        FileCmd::Stat(mut p) => {
            if on_this_machine() && p.terminal.is_none() {
                p.cwd = from_here(p.cwd.take());
            }
            let r = call("file.resolve", to(&p))?;
            let line = |(asked, f): (&String, &Value)| match f["path"].as_str() {
                Some(path) => format!("{:<8}{:>12}  {}", text(&f["kind"]), size(f), shown(path)),
                None => format!("{:<8}{:>12}  {}", text(&f["status"]), "", shown(asked)),
            };
            let found = r["found"].as_array().into_iter().flatten();
            let human = p.candidates.iter().zip(found).map(line).collect::<Vec<_>>().join("\n");
            Out { json: r, human }
        }
        FileCmd::Read(mut p) => {
            here_unless_on(&mut p.at);
            let r = call("file.read", to(&p))?;
            if asked {
                return Ok(Some(Out { json: r, human: String::new() }));
            }
            // Text, even when piped, as `hc read` does.
            use std::io::Write;
            let _ = std::io::stdout().write_all(r["text"].as_str().unwrap_or_default().as_bytes());
            let (first, last, lines) = (r["first"].as_u64(), r["last"].as_u64(), r["lines"].as_u64());
            if first > Some(1) || last < lines {
                eprintln!("[{CLI_NAME}] lines {}-{} of {}", r["first"], r["last"], r["lines"]);
            }
            return Ok(None);
        }
        FileCmd::Write(mut p) => {
            here_unless_on(&mut p.at);
            p.data = crate::put::encode(&piped(crate::files::MAX_BYTES)?);
            let r = call("file.write", to(&p))?;
            let human = format!("wrote {} ({} bytes)", r["path"].as_str().unwrap_or_default(), r["bytes"]);
            Out { json: r, human }
        }
        FileCmd::Edit(mut p) => {
            here_unless_on(&mut p.at);
            if p.old.len() != p.new.len() {
                return Err(RpcError::new("usage", "give a --new for each --old", "--old X --new Y"));
            }
            p.edits = p.old.drain(..).zip(p.new.drain(..)).map(|(old, new)| Edit { old, new }).collect();
            let r = call("file.edit", to(&p))?;
            let human = format!("edited {}", r["path"].as_str().unwrap_or_default());
            Out { json: r, human }
        }
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_name_takes_one_line_and_moves_nothing_on_the_screen() {
        assert_eq!(super::shown("a b\n\x1b[2Jé\u{9b}x"), "a b\u{fffd}\u{fffd}[2Jé\u{fffd}x");
    }
}
