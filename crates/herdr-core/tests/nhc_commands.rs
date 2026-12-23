//! What a person's `nhc` does at a terminal: `open` and bare `nhc`'s "new"
//! show in the devices' list (`run` does not), `server stop` asks, and `attach` says
//! when another device has the terminal. Scripts and `--json` are as they were.
#![cfg(all(unix, feature = "nearshell"))]

#[path = "common/guardian.rs"]
#[allow(dead_code)]
mod guardian;
#[path = "common/pair.rs"]
mod pair;

use pair::*;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Child, Command};
use std::time::Duration;

/// `cmd` at a terminal, and what it has shown so far.
struct Person {
    pty: Pty,
    child: Child,
    seen: Vec<u8>,
}

impl Person {
    fn runs(cmd: Command) -> Person {
        Person::on(Pty::new(100, 30), cmd, None)
    }

    fn runs_with_stderr(cmd: Command, stderr: std::process::Stdio) -> Person {
        Person::on(Pty::new(100, 30), cmd, Some(stderr))
    }

    fn on(pty: Pty, mut cmd: Command, stderr: Option<std::process::Stdio>) -> Person {
        let stderr = stderr.unwrap_or_else(|| pty.tty().into());
        let child = cmd.stdin(pty.tty()).stdout(pty.tty()).stderr(stderr).spawn().unwrap();
        Person { pty, child, seen: Vec::new() }
    }

    /// In a session of its own on that terminal, as a terminal window starts
    /// it: Ctrl+C there is a signal.
    fn runs_in_a_window(mut cmd: Command) -> Person {
        use std::os::unix::process::CommandExt;
        // SAFETY: async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                // Not what a background job running these tests ignores.
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            })
        };
        Person::runs(cmd)
    }

    fn sees(&mut self, want: &str) -> &mut Person {
        self.pty.until(&mut self.seen, want);
        self
    }

    fn types(&mut self, text: &str) -> &mut Person {
        self.pty.master.write_all(text.as_bytes()).unwrap();
        self
    }

    /// Reads on until the command ends: its exit code and all it showed.
    fn ends(mut self) -> (i32, String) {
        let status = eventually("the command to end", || {
            self.pty.drain(&mut self.seen);
            self.child.try_wait().unwrap()
        });
        self.pty.drain(&mut self.seen);
        (status.code().unwrap_or(-1), String::from_utf8_lossy(&self.seen).into_owned())
    }
}

fn person(core: &Core, args: &[&str]) -> Person {
    let mut cmd = core.cmd();
    cmd.args(args);
    Person::runs(cmd)
}

/// The devices' list: each entry's name and the terminals in it.
fn items(layout: &Value) -> Vec<(String, Vec<String>)> {
    fn leaves(n: &Value, out: &mut Vec<String>) {
        match n["terminal"]["address"].as_str() {
            Some(t) => out.push(t.into()),
            None => n["children"].as_array().into_iter().flatten().for_each(|c| leaves(c, out)),
        }
    }
    let of = |i: &Value| {
        let mut out = Vec::new();
        leaves(&i["root"], &mut out);
        (i["name"].as_str().unwrap().to_string(), out)
    };
    layout["items"].as_array().unwrap().iter().map(of).collect()
}

fn entry(name: &str, terminals: &[&str]) -> (String, Vec<String>) {
    (name.into(), terminals.iter().map(|t| t.to_string()).collect())
}

fn layout(core: &Core) -> Value {
    core.rpc("layout.get", json!({"items": true})).unwrap()
}

fn background(core: &Core) -> usize {
    layout(core)["background"].as_array().unwrap().len()
}

fn terminals(core: &Core) -> usize {
    core.json(&["ls", "--all"])["terminals"].as_array().unwrap().len()
}

/// A folder of the core's to run in: its name is the entry's.
fn folder(core: &Core) -> std::path::PathBuf {
    let dir = core.root.join("project");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn open_shows_a_program_in_the_list_and_attaches_to_it() {
    let s = Core::new("");
    let mut p = person(&s, &["open", "--name", "web", "sh"]);
    p.types("echo open-$((40+2))\r").sees("open-42");
    assert_eq!(items(&layout(&s)), [entry("web", &["t1"])]);
    assert!(s.json(&["get", "t1"])["parent"].is_null());

    // What is run inside it is its child and joins it as a pane, not a new entry.
    p.types(&format!("{NHC} run --bg sleep 300\r")).sees("t2 started");
    eventually("the child beside it", || (items(&layout(&s)) == [entry("web", &["t1", "t2"])]).then_some(()));
    assert_eq!(s.json(&["get", "t2"])["parent"], "t1");
    p.types("\x1c").sees("[detached from t1]");
    assert_eq!(p.ends().0, 0);
    assert_eq!(s.json(&["get", "t1"])["state"], "live");

    // A program that cannot start leaves nothing behind.
    let before = (terminals(&s), items(&layout(&s)));
    let (code, text) = person(&s, &["open", "/no/such/program"]).ends();
    assert!(code != 0 && text.contains("error:"), "{code}: {text}");
    // With no terminal to attach, nothing is started at all.
    for args in [&["open", "sleep", "300"][..], &["--json", "open", "sleep", "300"]] {
        let (e, code) = error(s.run(args));
        assert_eq!((e["kind"].as_str(), code), (Some("usage"), 2), "{e}");
        assert!(e["hint"].as_str().unwrap().contains("nhc open --bg"), "{e}");
    }
    assert_eq!((terminals(&s), items(&layout(&s))), before);

    // --bg needs none: a script gets its record, a person its address.
    let bg = s.json(&["open", "--bg", "--name", "logs", "sleep", "300"]);
    assert_eq!(
        (bg["state"].as_str(), bg["name"].as_str(), bg["agent"].as_str()),
        (Some("live"), Some("logs"), Some("sleep")),
        "{bg}"
    );
    let run = s.json(&["run", "--bg", "--name", "task", "sleep", "300"]);
    let fields = |r: &Value| r.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(fields(&bg), fields(&run), "the record run --bg gives");
    let address = bg["address"].as_str().unwrap().to_string();
    assert_eq!(items(&layout(&s))[1], entry("logs", &[&address]));
    let (code, text) = person(&s, &["open", "--bg", "sleep", "300"]).ends();
    assert!(code == 0 && text.trim_end().ends_with(" started"), "{code}: {text}");
    assert_eq!(items(&layout(&s)).len(), 3);
}

#[test]
fn new_in_the_picker_shows_the_shell_in_the_list() {
    let s = Core::new("");
    let mut cmd = s.cmd();
    cmd.env("SHELL", "/bin/sh").env("PWD", folder(&s)).current_dir(folder(&s));
    let mut p = Person::runs(cmd);
    p.sees("new").types("\r");
    // The entry first: keys typed while the picker closes would be lost.
    eventually("the entry", || (items(&layout(&s)) == [entry("project", &["t1"])]).then_some(()));
    std::thread::sleep(Duration::from_millis(300));
    p.types("echo new-$((40+2))\r").sees("new-42").types("\x1c").sees("[detached from t1]");
    assert_eq!(p.ends().0, 0);
}

/// `run` is for a result: it is not in the list, whoever types it.
#[test]
fn a_run_stays_out_of_the_list() {
    let s = Core::new("");
    assert_eq!(s.json(&["run", "--bg", "sleep", "300"])["address"], "t1");
    let out = s.run(&["run", "echo", "piped"]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "piped\n");
    let (code, text) = person(&s, &["run", "--bg", "sleep", "300"]).ends();
    assert!(code == 0 && text.contains("started"), "{code}: {text}");
    assert_eq!((items(&layout(&s)).len(), background(&s)), (0, 2));

    // Nor while a person waits for it.
    let mut p = person(&s, &["run", "echo run-$((40+2)); read x; exit 3"]);
    let running = eventually("it to run", || {
        let l = layout(&s);
        assert!(items(&l).is_empty(), "{l}");
        let waiting = l["background"].as_array().unwrap();
        Some(waiting.get(2)?["address"].as_str().unwrap().to_string())
    });
    s.json(&["keys", &running, "enter"]);
    p.sees("run-42");
    let (code, text) = p.ends();
    assert!(code == 3 && text.contains("(exit 3)"), "{code}: {text}");
    assert!(items(&layout(&s)).is_empty());

    // The picker lists what runs in the background.
    let mut p = person(&s, &[]);
    p.sees("new").sees("t1").types("\x03");
    p.ends();
}

#[test]
fn stopping_the_core_asks_a_person_and_no_one_else() {
    let s = Core::new("");
    s.json(&["run", "--bg", "sleep", "300"]);
    for (answer, code) in [("n\r", 130), ("\r", 130), ("\x04", 130)] {
        let mut p = person(&s, &["server", "stop"]);
        p.sees("1 live terminal").sees("[y/N]").types(answer);
        assert_eq!(p.ends().0, code, "{answer:?}");
    }
    assert_eq!(s.json(&["get", "t1"])["state"], "live");
    // Restarting keeps the programs: no question.
    assert_eq!(person(&s, &["server", "status"]).ends().0, 0);
    let mut p = person(&s, &["server", "stop"]);
    p.sees("[y/N]").types("y\r");
    let (code, text) = p.ends();
    assert!(code == 0 && text.contains("core stopped"), "{code}: {text}");
    assert!(herdr_core::platform::connect(&s.root.join("run/c.sock")).is_err());

    // No question for a script, nor for `--json` at a terminal.
    for at_terminal in [false, true] {
        let s = Core::new("");
        s.json(&["run", "--bg", "sleep", "300"]);
        if at_terminal {
            let (code, text) = person(&s, &["--json", "server", "stop"]).ends();
            assert!(code == 0 && text.contains("\"stopped\":true") && !text.contains("y/N"), "{text}");
        } else {
            let out = s.run(&["server", "stop"]);
            assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(value(out)["stopped"], true);
        }
    }
}

/// A device that took a terminal over has its typing: a person attaching to it
/// is told, and asked whether to take it.
#[test]
fn attaching_where_someone_else_types_says_so_and_offers_to_take_it() {
    let w = World::new();
    // Made by the device on box: the device's, which `attach` knows.
    let mut p = person(&w.mac, &["-m", "box", "open", "--name", "work", "sh"]);
    p.types("echo made-$((40+2))\r").sees("made-42").types("\x1c").sees("[detached from box/t1]");
    assert_eq!(p.ends().0, 0);
    let owners = || layout(&w.boxed)["owners"].as_object().unwrap().len();
    assert_eq!(owners(), 1);
    let (_, text) = person(&w.boxed, &["ls"]).ends();
    assert!(text.contains("#1 work [device "), "{text}");
    let (_, text) = person(&w.mac, &["-m", "box", "ls"]).ends();
    assert!(text.contains("#1 work [this device]"), "{text}");
    let mut p = person(&w.mac, &["-m", "box", "attach", "t1"]);
    p.types("echo again-$((40+2))\r").sees("again-42").types("\x1c").sees("[detached");
    let (_, text) = p.ends();
    assert!(!text.contains("[y/N]"), "{text}");

    // Box's own user: told who has it. No: watching, and it stays the device's.
    let mut p = person(&w.boxed, &["attach", "t1"]);
    p.sees("Device d0d0d0d0").sees("t1 \"work\"").sees("[y/N]").types("\r").sees("again-42");
    p.types("echo lost-$((40+2))\r");
    std::thread::sleep(Duration::from_millis(500));
    p.types("\x1c").sees("[detached from t1]");
    let (_, text) = p.ends();
    assert!(!text.contains("lost-42"), "{text}");
    assert_eq!(owners(), 1);
    // Not asked (nobody would see it): watching all the same.
    let mut cmd = w.boxed.cmd();
    cmd.args(["attach", "t1"]);
    let mut p = Person::runs_with_stderr(cmd, std::process::Stdio::null());
    p.sees("again-42").types("echo unasked-$((40+2))\r");
    std::thread::sleep(Duration::from_millis(500));
    p.types("\x1c");
    let (code, text) = p.ends();
    assert!(code == 0 && !text.contains("unasked-42"), "{code}: {text}");
    // Only watching: no question.
    let mut p = person(&w.boxed, &["attach", "--observe", "t1"]);
    p.sees("again-42").types("\x1c").sees("[detached from t1]");
    assert!(!p.ends().1.contains("[y/N]"));
    // Yes: box's user types into it from now on.
    let mut p = person(&w.boxed, &["attach", "t1"]);
    p.sees("[y/N]").types("y\r");
    eventually("box's user has it", || (owners() == 0).then_some(()));
    std::thread::sleep(Duration::from_millis(700));
    p.types("echo mine-$((40+2))\r").sees("mine-42").types("\x1c").sees("[detached from t1]");
    p.ends();

    // And the device is told in turn.
    let mut p = person(&w.mac, &["-m", "box", "attach", "t1"]);
    p.sees("That machine's user has box/t1 \"work\"").sees("[y/N]").types("y\r");
    eventually("the device has it again", || (owners() == 1).then_some(()));
    std::thread::sleep(Duration::from_millis(700));
    p.types("\x1c").sees("[detached from box/t1]");
    p.ends();
}

/// Puts itself in front of `core`: what asks about the layout gets `kind` for
/// an answer (none: the connection ends), all else is the core's own. Dropped,
/// the core has its socket back, to be stopped by.
fn without_layout(core: &Core, kind: Option<&'static str>) -> impl Drop + use<> {
    struct Back(std::path::PathBuf, std::path::PathBuf);
    impl Drop for Back {
        fn drop(&mut self) {
            let _ = std::fs::rename(&self.0, &self.1);
        }
    }
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::{UnixListener, UnixStream};
    let (front, real) = (core.root.join("run/c.sock"), core.root.join("run/real.sock"));
    std::fs::rename(&front, &real).unwrap();
    let listener = UnixListener::bind(&front).unwrap();
    let back = Back(real.clone(), front);
    let serve = move |client: UnixStream, core: UnixStream| -> std::io::Result<()> {
        let (mut asks, mut answers) = (BufReader::new(client.try_clone()?), BufReader::new(core.try_clone()?));
        let mut line = String::new();
        while asks.read_line(&mut line)? > 0 {
            let ask: Value = serde_json::from_str(&line)?;
            if ask["method"].as_str().unwrap_or_default().starts_with("layout.") {
                let Some(kind) = kind else { return Ok(()) };
                let e = json!({"code": -32000, "message": "not here", "data": {"kind": kind, "hint": ""}});
                writeln!(&client, "{}", json!({"jsonrpc": "2.0", "id": ask["id"], "error": e}))?;
            } else {
                (&core).write_all(line.as_bytes())?;
                let mut answer = String::new();
                answers.read_line(&mut answer)?;
                (&client).write_all(answer.as_bytes())?;
            }
            if ask["params"]["framed"] == true {
                // Frames from here on, both ways.
                let (mut to, end) = (core.try_clone()?, core.try_clone()?);
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut asks, &mut to);
                    let _ = end.shutdown(std::net::Shutdown::Write);
                });
                std::io::copy(&mut answers, &mut &client)?;
                return client.shutdown(std::net::Shutdown::Both);
            }
            line.clear();
        }
        Ok(())
    };
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let real = real.clone();
            std::thread::spawn(move || UnixStream::connect(real).and_then(|core| serve(client, core)));
        }
    });
    back
}

/// Who has a terminal is asked only to say so: a core that answers that
/// question some other way is attached to all the same.
#[test]
fn attaching_does_not_need_to_know_who_has_the_terminal() {
    for kind in ["client_outdated", "unknown_method", "layout_unavailable", "an_error_of_later"] {
        let w = World::new();
        w.boxed.json(&["run", "--bg", "sh"]);
        let _front = without_layout(&w.boxed, Some(kind));
        for (core, args, pick) in [
            (&w.boxed, &["attach", "t1"][..], ""),
            (&w.boxed, &["attach"], "\r"),
            (&w.boxed, &[], "\x1b[B\r"),
            (&w.mac, &["-m", "box", "attach", "t1"], ""),
            (&w.mac, &["-m", "box"], "\x1b[B\r"),
        ] {
            let mut p = person(core, args);
            if !pick.is_empty() {
                p.sees("t1").types(pick);
                std::thread::sleep(Duration::from_millis(500));
            }
            p.types("echo in-$((40+2))\r").sees("in-42").types("clear\r\x1c").sees("[detached from");
            let (code, text) = p.ends();
            assert!(code == 0 && !text.contains("[y/N]") && !text.contains("not here"), "{kind} {args:?}: {text}");
        }
        if kind == "an_error_of_later" {
            continue;
        }
        // The list's "new" runs its shell and says devices do not show it.
        for (core, args) in [(&w.boxed, &[][..]), (&w.mac, &["-m", "box"])] {
            let mut p = person(core, args);
            p.sees("new").types("\r").sees(&format!("your devices do not show it ({kind})"));
            std::thread::sleep(Duration::from_millis(700));
            p.types("\x1c").sees("[detached from");
            assert_eq!(p.ends().0, 0);
        }
    }
    // A connection that ends there is no answer.
    let s = Core::new("");
    s.json(&["run", "--bg", "sh"]);
    let _front = without_layout(&s, None);
    let (code, text) = person(&s, &["attach", "t1"]).ends();
    assert!(code == 5 && text.contains("error:"), "{code}: {text}");
    // Nor is there anything to attach to where there is no such terminal.
    let (code, text) = person(&s, &["attach", "t9"]).ends();
    assert!(code == 3 && text.contains("t9"), "{code}: {text}");
}

/// Taking a terminal takes it alone, whatever was made beside it, and says
/// which; a name is never guessed at.
#[test]
fn taking_a_terminal_says_what_was_taken() {
    let w = World::new();
    w.mac.json(&["-m", "box", "open", "--bg", "--name", "work", "cat"]);
    w.mac.json(&["-m", "box", "open", "--bg", "--name", "two", "cat"]);
    let owners = || layout(&w.boxed)["owners"].as_object().unwrap().len();
    let mut p = person(&w.boxed, &["attach", "t2"]);
    p.sees("has t2 \"two\"").sees("[y/N]").types("\x04");
    assert_eq!((p.ends().0, owners()), (130, 2));
    let (code, text) = person(&w.boxed, &["takeover", "two"]).ends();
    assert!(code == 0 && text.trim_end().ends_with("taken over t2"), "{code}: {text}");
    assert_eq!(owners(), 1);
    // The name `ls` shows and the one devices show are two terminals here.
    w.boxed.json(&["run", "--bg", "--name", "work", "cat"]);
    let (e, _) = error(w.mac.cmd().args(["--json", "-m", "box", "takeover", "work"]).output().unwrap());
    assert!(e["kind"] == "ambiguous" && e["message"].as_str().unwrap().contains("box/t1 and box/t3"), "{e}");
    let (e, code) = error(w.boxed.cmd().args(["--json", "takeover", ""]).output().unwrap());
    assert_eq!((e["kind"].as_str(), code, owners()), (Some("usage"), 2, 1), "{e}");
}

/// No room for another in the list: the picker's "new" still gives a shell.
#[test]
fn new_in_the_picker_works_without_room_in_the_list() {
    let s = Core::new("");
    s.json(&["open", "--bg", "cat"]);
    let l = layout(&s);
    let item = &l["items"][0];
    let stream = herdr_core::platform::connect(&s.root.join("run/c.sock")).unwrap();
    // The layout is limited in bytes, a name in characters: one of many bytes fills it.
    let fill = |bytes: usize| {
        let edit = json!({"operation": {"renameItem": {"item": item["id"], "name": format!("e{}", "\u{301}".repeat(bytes / 2))}},
            "expected": [{"id": item["id"], "generation": item["generation"]}]});
        herdr_core::client::call(&stream, "layout.apply", json!({"edits": [edit]}))
    };
    let full = (0..200).map(|n| 208 * 1024 - n * 100).find(|bytes| fill(*bytes).is_ok());
    assert!(full.is_some());
    let (code, text) = person(&s, &["open", "cat"]).ends();
    assert!(code != 0 && text.contains("too big"), "{code}: {text}");
    assert_eq!(terminals(&s), 1, "open left nothing");
    let mut cmd = s.cmd();
    cmd.env("SHELL", "/bin/sh");
    let mut p = Person::runs(cmd);
    p.sees("new").types("\r").sees("your devices do not show it (capacity)");
    std::thread::sleep(Duration::from_millis(700));
    p.types("\x1c").sees("[detached from t");
    assert_eq!(p.ends().0, 0);
    assert_eq!((terminals(&s), background(&s)), (2, 1));
}

/// The list catches signals while it is up; the question after it must end by
/// Ctrl+C or a kill as any does, and the attach after that by its own rules.
#[test]
fn a_question_after_the_list_ends_by_ctrl_c_or_a_kill() {
    use std::os::unix::process::ExitStatusExt;
    let w = World::new();
    let mut p = person(&w.mac, &["-m", "box", "open", "--name", "wo\u{7}rk", "sh"]);
    p.types("echo made-$((40+2))\r").sees("made-42").types("\x1c").sees("[detached from box/t1]");
    p.ends();
    for (args, down) in [(&[][..], "\x1b[B"), (&["attach"], "")] {
        for (how, signal) in [("\x03", libc::SIGINT), ("", libc::SIGTERM)] {
            let mut cmd = w.boxed.cmd();
            cmd.args(args);
            let mut p = Person::runs_in_a_window(cmd);
            p.sees("t1").types(down);
            std::thread::sleep(Duration::from_millis(200));
            // The name without its control character.
            p.types("\r").sees("has t1 \"work\"").sees("[y/N]");
            if how.is_empty() {
                // SAFETY: a signal to the test's own child.
                unsafe { libc::kill(p.child.id() as i32, signal) };
            }
            p.types(how);
            // Reading on: macOS keeps a session's leader until its terminal is read.
            let ended = eventually("the question to end", || {
                p.pty.drain(&mut p.seen);
                p.child.try_wait().unwrap()
            });
            assert_eq!(ended.signal(), Some(signal), "{args:?} {how:?}");
        }
    }
    // Under nohup a HUP stays ignored at the question.
    let mut cmd = w.boxed.cmd();
    // SAFETY: an async-signal-safe call between fork and exec.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        })
    };
    let mut p = Person::runs(cmd);
    p.sees("t1").types("\x1b[B");
    std::thread::sleep(Duration::from_millis(200));
    p.types("\r").sees("[y/N]");
    // SAFETY: signals to the test's own child.
    unsafe { libc::kill(p.child.id() as i32, libc::SIGHUP) };
    std::thread::sleep(Duration::from_millis(500));
    assert!(p.child.try_wait().unwrap().is_none(), "a HUP it was to ignore ended it");
    unsafe { libc::kill(p.child.id() as i32, libc::SIGTERM) };
    assert_eq!(p.child.wait().unwrap().signal(), Some(libc::SIGTERM));
    // Watching after the question: a kill gives the terminal back first.
    let mut p = person(&w.boxed, &[]);
    p.sees("t1").types("\x1b[B");
    std::thread::sleep(Duration::from_millis(200));
    p.types("\r").sees("[y/N]").types("\r").sees("made-42");
    // SAFETY: as above.
    unsafe { libc::kill(p.child.id() as i32, libc::SIGTERM) };
    let ended = eventually("the attach to end", || {
        p.pty.drain(&mut p.seen);
        p.child.try_wait().unwrap()
    });
    assert_eq!(ended.signal(), None, "it left by itself");
    assert!(p.pty.cooked());
}

/// The core is started outside the desktop login: what a person starts from
/// it gets that login's display and session bus, and nothing else of theirs.
#[cfg(all(target_os = "linux", not(feature = "managed")))]
#[test]
fn a_program_a_person_starts_gets_their_desktop_session() {
    let s = Core::new("");
    let env_of = |args: &[&str], ssh: bool| {
        let file = s.root.join(format!("env-{}", herdr_core::platform::random_hex()));
        let mut cmd = s.cmd();
        cmd.env("DISPLAY", "elsewhere:7").env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/x/bus").env("API_TOKEN", "x");
        if ssh {
            cmd.env("SSH_CONNECTION", "100.1.1.1 1 100.2.2.2 22");
        }
        cmd.args(args).arg(format!("env > {0}.part; mv {0}.part {0}; sleep 300", file.display()));
        let mut p = Person::runs(cmd);
        let text = eventually("its environment", || {
            p.pty.drain(&mut p.seen);
            std::fs::read_to_string(&file).ok()
        });
        let _ = p.child.kill();
        let _ = p.child.wait();
        assert!(!text.contains("API_TOKEN"), "{text}");
        // By value: the core has its own bus where systemd's user manager runs.
        let theirs = ["DISPLAY=elsewhere:7", "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/x/bus"];
        text.lines().filter(|l| theirs.contains(l)).count()
    };
    assert_eq!(env_of(&["open"], false), 2);
    assert_eq!(env_of(&["open"], true), 0, "an ssh login's is not a desktop's");
    assert_eq!(env_of(&["run", "--bg"], false), 0, "a run's environment is as upstream's");
    let logs = s.root.join("state/herdr-core/default/core.log");
    assert!(!std::fs::read_to_string(logs).unwrap_or_default().contains("elsewhere:7"));
}

/// The list from the command line: each change is what every device shows.
#[test]
fn the_list_is_shown_renamed_moved_and_closed_from_the_command_line() {
    let s = Core::new("");
    s.json(&["open", "--bg", "--name", "web", "cat"]);
    s.json(&["open", "--bg", "--name", "api", "cat"]);
    s.json(&["run", "--bg", "--name", "job", "cat"]);
    // ls says where each is, to people and to programs.
    let (_, text) = person(&s, &["ls"]).ends();
    assert!(text.contains("#1 web") && text.contains("#2 api") && text.contains("background"), "{text}");
    let rows = s.json(&["ls"])["terminals"].clone();
    let row = |t: &str| rows.as_array().unwrap().iter().find(|r| r["address"] == t).unwrap()["item"].clone();
    assert_eq!((&row("t1")["name"], row("t3")), (&json!("web"), Value::Null));
    let l = layout(&s);
    let first = json!({"id": l["items"][0]["id"], "name": "web", "place": 1, "owner": null, "mine": false,
        "pane": {"id": l["items"][0]["root"]["id"], "name": null, "zoomed": false}});
    assert_eq!(row("t1"), first);

    let (e, _) = error(s.cmd().args(["--json", "rename", "t3", "x"]).output().unwrap());
    assert!(e["kind"] == "not_found" && e["hint"].as_str().unwrap().contains("nhc show t3"), "{e}");
    s.json(&["show", "job"]);
    s.json(&["show", "t3"]); // again: it is there already
    s.json(&["rename", "t2", "server"]);
    s.json(&["mv", "job", "--before", "web"]);
    assert_eq!(items(&layout(&s)), [entry("job", &["t3"]), entry("web", &["t1"]), entry("server", &["t2"])]);
    s.json(&["mv", "job"]);
    assert_eq!(items(&layout(&s))[2], entry("job", &["t3"]));

    // A pane beside another, and out again as a terminal of its own.
    s.json(&["pane", "split", "t1", "cat"]);
    assert_eq!(items(&layout(&s))[0], entry("web", &["t1", "t4"]));
    s.json(&["pane", "out", "t4", "--name", "own"]);
    assert_eq!(items(&layout(&s))[..2], [entry("web", &["t1"]), entry("own", &["t4"])]);
    let (e, _) = error(s.cmd().args(["--json", "pane", "out", "t4"]).output().unwrap());
    assert_eq!(e["kind"], "invalid_params");

    // Closing ends every pane: a person is asked, a script is not.
    s.json(&["pane", "mv", "t4", "--beside", "t1"]);
    let mut p = person(&s, &["close", "web"]);
    p.sees("Close t1 \"web\"? The programs in its 2 panes end.").sees("[y/N]").types("n\r");
    assert_eq!((p.ends().0, items(&layout(&s)).len()), (130, 3));
    let mut p = person(&s, &["close", "web"]);
    p.sees("[y/N]").types("y\r");
    let (code, text) = p.ends();
    assert!(code == 0 && text.contains("closed t1 \"web\""), "{code}: {text}");
    s.json(&["close", "server"]);
    assert_eq!(items(&layout(&s)), [entry("job", &["t3"])]);
    eventually("their programs ended", || (terminals(&s) == 1).then_some(()));
}
