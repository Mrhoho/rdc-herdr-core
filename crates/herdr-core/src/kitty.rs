//! Kitty key flags a program left behind on a Windows terminal. A program
//! that asked for kitty keys and ended without taking them back (killed, or
//! crashed) leaves them on the screen: the shell that gets the terminal back
//! reads console key events, and would get Esc as `ESC [ 27 u`. On a terminal
//! whose program asked for win32-input-mode (ConPTY's ask, so Windows only),
//! once the program in front when the flags were set has ended and the
//! terminal's own shell is back at its prompt, the core clears them on both
//! screens, and so do its viewers: online for the screen they show, by a
//! repaint for the other. Elsewhere shells set kitty keys themselves (fish):
//! nothing is cleared there.

use crate::foreground::Foreground;
use crate::runtime::{Core, State};

/// One terminal's flags, from their setting until they are cleared.
#[derive(Default)]
pub struct Residue {
    /// Set since the last sample: the next program found in front set them.
    pending: bool,
    /// That program: its pid and start time.
    setter: Option<(u32, u64)>,
}

impl Residue {
    /// The program set kitty flags.
    pub fn set(&mut self) {
        self.pending = true;
    }

    /// One foreground sample: `front` the program in front and its start
    /// time; `at_root` whether that is the terminal's shell at its prompt;
    /// `ended` whether a process has ended. True: clear the flags now.
    pub fn sample(
        &mut self,
        front: Option<(u32, Option<u64>)>,
        at_root: bool,
        ended: impl Fn((u32, u64)) -> bool,
    ) -> bool {
        if at_root {
            if std::mem::take(&mut self.pending) {
                // Set with the shell in front: by the shell, by a program gone
                // within a sample, or by one it does not wait for. Not known.
                self.setter = None;
                return false;
            }
            return self.setter.is_some_and(ended);
        }
        if self.pending
            && let Some((pid, Some(start))) = front
        {
            self.pending = false;
            self.setter = Some((pid, start));
        }
        false
    }
}

/// Before a Windows terminal's repaint: a viewer's kitty key flags on both
/// screens set as the core's (the repaint sets only the active screen's).
pub(crate) fn repaint_prefix(st: &State, id: u32) -> Vec<u8> {
    let on_alt = st.screens.get(&id).is_some_and(|s| s.alt_screen());
    let alternate = if on_alt { 0 } else { st.kitty_alt.get(&id).copied().unwrap_or(0) };
    ghostty_vt::Terminal::kitty_keys_prefix(alternate)
}

impl Core {
    /// After terminal `id`'s foreground sample: clears what its program left.
    pub(crate) fn kitty_sample(&self, st: &mut State, id: u32, front: Option<&Foreground>) {
        let Some(t) = st.reg.terminals.get(&id) else { return };
        if !t.win32_input {
            st.kitty.remove(&id);
            return;
        }
        let Some(residue) = st.kitty.get_mut(&id) else { return };
        let at_root = front.is_some_and(|f| Some(f.pid as u32) == t.pid && crate::foreground::shell_root(f));
        // Its start time only when it may be the one that set them.
        let pending = residue.pending;
        let front =
            front.map(|f| (f.pid as u32, pending.then(|| crate::platform::process_started(f.pid as u32)).flatten()));
        let ended = |(pid, start)| crate::platform::process_started(pid) != Some(start);
        // Not between sequences, or a read scrolls the screen: the next sample.
        let ready = st.screens.get(&id).is_some_and(|s| s.at_ground()) && !st.stitching.contains(&id);
        if !residue.sample(front, at_root, ended) || !ready {
            return;
        }
        st.kitty.remove(&id);
        let (shown, other) = st.screens.get_mut(&id).expect("ready").clear_kitty_flags();
        st.kitty_alt.insert(id, 0);
        // Marked viewers repaint through their queue; unmarked ones get the
        // first paint as data (as when they fall behind). One waiting for a
        // resize repaint gets nothing now: that repaint carries this.
        let (mut marked, mut unmarked) = (Vec::new(), Vec::new());
        for (index, v) in st.viewers.get_mut(&id).into_iter().flatten().enumerate() {
            if !v.marks && v.repaint_pending {
                continue;
            }
            let mut sent = true;
            if shown {
                v.conn.with(|out| sent = out.data(v.channel, b"\x1b[=0;1u"));
            }
            if other || !sent {
                if v.marks { marked.push((v.conn.clone(), v.channel)) } else { unmarked.push(index) }
            }
        }
        for (conn, channel) in marked {
            self.enqueue_paint(st, id, &conn, channel, 0, crate::paint::Reason::Resync, false, 0);
        }
        if !unmarked.is_empty() {
            let paint = crate::viewers::first_paint(st, id, 0);
            let viewers = st.viewers.get_mut(&id).expect("viewers to repaint");
            for index in unmarked {
                let v = &viewers[index];
                v.conn.with(|out| {
                    if !out.data(v.channel, &paint) {
                        // Too far behind: its backlog is gone, the paint replaces it.
                        out.data(v.channel, &paint);
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: Option<(u32, Option<u64>)> = Some((1, None));

    #[test]
    fn flags_clear_once_their_setter_ended_and_the_shell_is_back() {
        let mut r = Residue::default();
        let gone = |ended: bool| move |_| ended;
        r.set();
        // An agent came to the front and set them at its start: it is named the next sample.
        assert!(!r.sample(Some((7, Some(70))), false, gone(true)));
        assert_eq!(r.setter, Some((7, 70)));
        // Still running, though the shell is in front (its parent ended): kept.
        assert!(!r.sample(ROOT, true, gone(false)));
        // Ended, but another program is in front: kept until the shell is.
        assert!(!r.sample(Some((8, Some(80))), false, gone(true)));
        assert!(r.sample(ROOT, true, gone(true)));
        // Set again by the next agent: that one counts.
        r.set();
        assert!(!r.sample(Some((9, Some(90))), false, gone(false)));
        assert_eq!(r.setter, Some((9, 90)));
    }

    #[test]
    fn flags_set_with_the_shell_in_front_are_left_alone() {
        let mut r = Residue::default();
        r.set();
        assert!(!r.sample(ROOT, true, |_| true));
        assert!(!r.sample(ROOT, true, |_| true), "who set them is not known");
        // A program the shell runs next does not inherit them.
        assert!(!r.sample(Some((5, Some(50))), false, |_| true));
        assert!(!r.sample(ROOT, true, |_| true));
        // Unless it sets them itself.
        r.set();
        assert!(!r.sample(Some((5, Some(50))), false, |_| true));
        assert!(r.sample(ROOT, true, |_| true));
    }

    #[test]
    fn a_setter_whose_start_time_could_not_be_read_is_not_named() {
        let mut r = Residue::default();
        r.set();
        assert!(!r.sample(Some((7, None)), false, |_| true));
        assert!(r.pending, "named by a later sample");
        assert!(!r.sample(None, false, |_| true));
        assert!(!r.sample(Some((7, Some(70))), false, |_| true));
        assert!(r.sample(ROOT, true, |_| true));
    }
}
