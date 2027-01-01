//! Viewers: raw attach streams on framed connections. First paint, live
//! bytes (minus answered queries), input, and who sets the size.

use crate::branding::COMMAND as CLI_NAME;
use crate::holder_proto as proto;
use crate::relay::image_answer_wait;
use crate::rpc::RpcError;
use crate::runtime::{Core, State};
use crate::wire::Conn;
use ghostty_vt::Rgb;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;

#[cfg(test)]
mod tests;

/// What a viewer's own terminal looks like, reported by the client.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Default, Debug, PartialEq)]
pub struct Display {
    /// Sparse default ANSI palette, keys 0..255, values #rrggbb. Some({}) resets
    /// to the built-in palette; omission keeps the previously known palette.
    #[serde(default, deserialize_with = "palette")]
    pub palette: Option<std::collections::BTreeMap<u8, String>>,
    /// Explicit dark/light preference; absent derives from the default background.
    pub dark: Option<bool>,
    /// Default foreground as `#rrggbb`.
    pub fg: Option<String>,
    /// Default background as `#rrggbb`.
    pub bg: Option<String>,
    /// Cursor color as `#rrggbb`.
    pub cursor: Option<String>,
    /// Cell size in pixels: `[width, height]`.
    pub cell: Option<[u32; 2]>,
}

pub struct Viewer {
    pub marks: bool,
    // A marked paint replaces the receiver's parser, including its history.
    history: usize,
    suppressed: u64,
    pub conn: Arc<Conn>,
    pub channel: u32,
    pub observe: bool,
    resize_notifications: bool,
    pub(crate) repaint_pending: bool,
    size: (u16, u16),
    /// None: not active since it came back after a dropped line.
    active_at: Option<Instant>,
    display: Display,
    /// An unfinished sequence exceeded continuation tracking; skip its tail.
    pub(crate) recovering: bool,
    answers: crate::relay::Answers,
}

impl Display {
    /// Answer the program's color and cell-size queries with these facts.
    pub(crate) fn apply(&self, screen: &mut ghostty_vt::Terminal) -> std::io::Result<()> {
        let entries = self.palette.as_ref().map(|p| {
            p.iter().map(|(i, c)| (*i, rgb(&Some(c.clone())).expect("validated palette"))).collect::<Vec<_>>()
        });
        screen.set_palette(entries.as_deref())?;
        screen.set_display(rgb(&self.fg), rgb(&self.bg), rgb(&self.cursor), self.cell.map(|[w, h]| (w, h)));
        screen.set_dark(self.dark);
        Ok(())
    }
}

fn rgb(hex: &Option<String>) -> Option<Rgb> {
    let hex = hex.as_deref()?.strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6)?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn palette<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<std::collections::BTreeMap<u8, String>>, D::Error> {
    let value = Option::<std::collections::BTreeMap<u8, String>>::deserialize(deserializer)?;
    if value.as_ref().is_some_and(|p| p.values().any(|v| rgb(&Some(v.clone())).is_none())) {
        return Err(serde::de::Error::custom("invalid_palette"));
    }
    Ok(value)
}

pub struct AttachRequest {
    pub marks: bool,
    pub observe: bool,
    pub resize_notifications: bool,
    pub history: usize,
    pub size: (u16, u16),
    pub display: Display,
    pub resumed: bool,
}

impl Core {
    /// Adds a viewer: queues the first paint, then every live byte follows in order.
    pub fn attach(&self, conn: &Arc<Conn>, id: u32, req: AttachRequest) -> Result<u32, RpcError> {
        let mut st = self.lock();
        conn.admit(&st)?;
        if let Some(t) = st.reg.terminals.get(&id) {
            t.check_program()?;
        }
        if !st.screens.contains_key(&id) {
            return Err(RpcError::new(
                "finished",
                format!("{} has finished", crate::terminals::address(id)),
                format!("read what it left: {CLI_NAME} read {}", crate::terminals::address(id)),
            ));
        }
        let channel = conn.new_channel();
        let recovering = st.screens[&id].continuation().is_none();
        st.viewers.entry(id).or_default().push(Viewer {
            marks: req.marks,
            history: req.history,
            suppressed: 0,
            conn: conn.clone(),
            channel,
            observe: req.observe,
            resize_notifications: req.observe && req.resize_notifications,
            repaint_pending: false,
            size: req.size,
            active_at: (!req.resumed).then(Instant::now),
            display: req.display,
            recovering,
            answers: Default::default(),
        });
        if !req.observe {
            self.apply_size(&mut st, id);
        }
        if req.marks {
            st.viewers.get_mut(&id).unwrap().last_mut().unwrap().recovering = false;
            conn.with(|out| {
                out.open_viewer(channel, true, self.paint_budget.clone());
                out.pause(channel);
            });
            self.enqueue_paint(&st, id, conn, channel, req.history, crate::paint::Reason::Attach, false, 0);
            return Ok(channel);
        }
        let paint = first_paint(&st, id, req.history);
        st.viewers.get_mut(&id).unwrap().last_mut().unwrap().repaint_pending = false;
        conn.with(|out| {
            out.open_paused(channel);
            if req.observe && req.resize_notifications {
                let t = &st.reg.terminals[&id];
                let size = [t.cols.to_le_bytes(), t.rows.to_le_bytes()].concat();
                out.resize(channel, &size);
            }
            out.data(channel, &paint);
        });
        Ok(channel)
    }

    /// A single runtime task owns image deadlines, including output from holder threads.
    pub async fn expire_image_answers(self: Arc<Self>) {
        loop {
            let next = {
                let mut st = self.lock();
                let now = tokio::time::Instant::now();
                let due: Vec<_> = st
                    .image_deadlines
                    .iter()
                    .filter(|(_, (_, at))| *at <= now)
                    .map(|(&id, &(wait, _))| (id, wait))
                    .collect();
                for (id, wait) in due {
                    st.image_deadlines.remove(&id);
                    let late = st.relays.get_mut(&id).map(|r| r.expire(wait)).unwrap_or_default();
                    let Some(gate) = st.gates.get_mut(&id) else { continue };
                    let late = gate.viewer(&late, false);
                    if let Some(link) = st.link(id) {
                        link.input(id, &late);
                    }
                }
                st.image_deadlines.values().map(|&(_, at)| at).min()
            };
            match next {
                Some(at) => tokio::select! {
                    _ = tokio::time::sleep_until(at) => {}
                    _ = self.image_due.notified() => {}
                },
                None => self.image_due.notified().await,
            }
        }
    }

    /// Program output: through the relay to the screen and every viewer,
    /// then whatever status or title it reported.
    pub fn output(self: &Arc<Self>, st: &mut State, id: u32, bytes: &[u8]) {
        st.last_output.insert(id, Instant::now());
        *st.output_seq.entry(id).or_default() += 1;
        if let Some(t) = st.reg.terminals.get_mut(&id) {
            t.printed += bytes.iter().filter(|b| **b == b'\n').count() as u64;
        }
        // While a read scrolls the app, its frames are ours alone: viewers get one repaint after.
        let scrolling = st.stitching.contains(&id);
        let instance = st.reg.terminals.get(&id).and_then(|t| t.holder.clone());
        // Only viewers that may type answer the program's queries.
        let typist = self.typist(st, id);
        let State { screens, relays, viewers, holders, output_watch, gates, reg, .. } = st;
        let holder = holders.iter().find(|l| Some(&l.instance) == instance.as_ref());
        let Some(screen) = screens.get_mut(&id) else { return };
        let relay = relays.entry(id).or_default();
        let recovering = viewers.get(&id).into_iter().flatten().any(|v| v.recovering);
        let (out, recovered) = if recovering {
            let kitty_keys = cfg!(windows) && reg.terminals.get(&id).is_some_and(|t| t.win32_keys());
            relay.feed_to_ground(screen, bytes, kitty_keys)
        } else {
            (relay.feed(screen, bytes), None)
        };
        let win32_input = relay.win32_input.take();
        let kitty_set = std::mem::take(&mut relay.kitty_set);
        if let Some(watchers) = output_watch.get_mut(&id).filter(|_| !scrolling) {
            watchers.retain(|w| w.send(out.clone()).is_ok());
        }
        relay.expect_answers(
            viewers
                .get_mut(&id)
                .into_iter()
                .flatten()
                .filter(|v| !v.observe && Self::may(&typist, &v.conn))
                .map(|v| &mut v.answers),
        );
        let (replies, wait) = relay.take_replies(screen, answering(viewers.get(&id), &typist));
        let replies = ordered_replies(gates.entry(id).or_default(), &replies);
        if let Some(link) = holder {
            link.input(id, &replies);
        }
        if let Some(wait) = wait {
            st.image_deadlines.insert(id, (wait, tokio::time::Instant::now() + image_answer_wait()));
            self.image_due.notify_one();
        }
        let reports = screen.take_status_reports();
        let title = screen.take_title_changed().then(|| screen.title());
        let full_screen = screen.alt_screen();
        // Before any repaint below, so it carries the mode this output just set.
        if let Some(on) = win32_input
            && let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.win32_input != on)
        {
            t.win32_input = on;
            self.save(st);
        }
        if kitty_set && st.reg.terminals.get(&id).is_some_and(|t| t.win32_keys()) {
            st.kitty.entry(id).or_default().set();
        }
        let recovered = recovered.map(|(at, paint)| {
            let mut paint = paint_state(st, id, paint);
            paint.extend_from_slice(&out[at..]);
            paint
        });
        let mut marked_behind = Vec::new();
        for v in st.viewers.get_mut(&id).into_iter().flatten().filter(|v| v.marks) {
            if scrolling {
                v.suppressed = v.suppressed.saturating_add(out.len() as u64);
            } else if !v.conn.outbox().data(v.channel, &out) {
                marked_behind.push((v.conn.clone(), v.channel));
            } else {
                v.conn.wake.notify_one();
            }
        }
        let mut behind = Vec::new();
        for (index, v) in
            st.viewers.get_mut(&id).into_iter().flatten().enumerate().filter(|(_, v)| !scrolling && !v.marks)
        {
            if v.repaint_pending {
                continue;
            }
            let bytes = if v.recovering {
                let Some(paint) = &recovered else { continue };
                v.recovering = false;
                paint
            } else {
                &out
            };
            v.conn.with(|ob| {
                if !ob.data(v.channel, bytes) {
                    behind.push(index);
                }
            });
        }
        if !behind.is_empty() {
            let paint = first_paint(st, id, 0);
            let recovering = st.screens[&id].continuation().is_none();
            let viewers = st.viewers.get_mut(&id).expect("viewers with queued output");
            for index in behind {
                let v = &mut viewers[index];
                v.recovering = recovering;
                v.conn.with(|ob| {
                    ob.data(v.channel, &paint);
                });
            }
        }
        if full_screen && let Some(t) = st.reg.terminals.get_mut(&id) {
            t.full_screen = true;
        }
        if !reports.is_empty() {
            self.report_status(st, id, &reports);
        }
        if let Some(title) = title {
            st.reg.terminals.get_mut(&id).expect("live terminal").title = title.clone();
            self.save_soon();
            self.emit(st, "title", id, serde_json::json!({"title": title}));
        }
        for (conn, channel) in marked_behind {
            self.enqueue_paint(st, id, &conn, channel, 0, crate::paint::Reason::Resync, false, 0);
        }
    }

    /// Applies 7501 reports and tells subscribers what changed.
    pub fn report_status(&self, st: &mut State, id: u32, reports: &[ghostty_vt::StatusReport]) {
        let word = |st: &State| crate::status::state(&st.reg.terminals[&id]).map(String::from);
        let mut word_changed = false;
        for r in reports {
            let was = word(st);
            let t = st.reg.terminals.get_mut(&id).expect("live terminal");
            let change = crate::status::apply(t, r);
            self.status_changed(st, id, change);
            word_changed |= word(st) != was;
        }
        // Losing the holder too (a reboot) leaves no tail to replay: queue a new word,
        // and with it a turn or news, for immediate persistence. Messages and progress can wait.
        if word_changed { self.save(st) } else { self.save_soon() }
    }

    pub fn status_changed(&self, st: &mut State, id: u32, change: crate::status::Change) {
        let t = st.reg.terminals.get_mut(&id).expect("reported terminal");
        let first_task_finished = t.first_task_turn.is_some_and(|turn| {
            t.turn > turn
                || change.stuck
                || (change.root_report
                    && t.status.as_ref().is_some_and(|s| matches!(s.state.as_str(), "done" | "blocked" | "error")))
        });
        if first_task_finished {
            t.first_task_turn = None;
        }
        let (status, records, turn, reported) = (t.status.clone(), t.records.clone(), t.turn, t.reported);
        if change.status {
            self.emit(
                st,
                "status",
                id,
                serde_json::json!({"status": status, "records": records, "reported": reported}),
            );
        }
        if change.turn_ended {
            let state = status.map(|s| s.state);
            self.emit(st, "turn", id, serde_json::json!({"turn": turn, "state": state}));
        }
        if (change.turn_ended || change.stuck || first_task_finished) && st.reg.terminals[&id].is_live() {
            self.news(st, id);
        }
    }

    fn viewer<'a>(st: &'a mut State, conn: &Arc<Conn>, channel: u32) -> Option<(u32, &'a mut Viewer)> {
        st.viewers.iter_mut().find_map(|(id, vs)| {
            vs.iter_mut().find(|v| Arc::ptr_eq(&v.conn, conn) && v.channel == channel).map(|v| (*id, v))
        })
    }

    /// Typing, resizing or focusing makes a viewer the one whose size and colors count.
    fn touch(&self, st: &mut State, conn: &Arc<Conn>, channel: u32, f: impl FnOnce(&mut Viewer)) -> Option<u32> {
        let (id, v) = Self::viewer(st, conn, channel)?;
        f(v);
        if v.observe {
            return None;
        }
        v.active_at = Some(Instant::now());
        self.apply_size(st, id);
        Some(id)
    }

    /// Who may type into terminal `id` and size it: None, any viewer;
    /// otherwise only connections acting for that owner (None inside: this
    /// machine's user). An item a device took over is that device's alone.
    fn typist(&self, st: &State, id: u32) -> Option<Option<String>> {
        #[cfg(feature = "nearshell")]
        {
            let declared = |vs: &Vec<Viewer>| vs.iter().any(|v| v.conn.declared.get().is_some());
            if st.owners.is_empty() && !st.viewers.get(&id).is_some_and(declared) {
                return None;
            }
            let t = st.reg.terminals.get(&id)?;
            let item = st.layout.doc.item_of(&self.info.id, &t.address)?;
            Some(st.owners.owner(item).map(String::from))
        }
        #[cfg(not(feature = "nearshell"))]
        {
            let _ = (st, id);
            None
        }
    }

    /// Whether `conn` may type, given the terminal's `typist`.
    fn may(typist: &Option<Option<String>>, conn: &Conn) -> bool {
        #[cfg(feature = "nearshell")]
        {
            typist.as_ref().is_none_or(|owner| owner.as_deref() == conn.declared.get().map(|d| d.device.as_str()))
        }
        #[cfg(not(feature = "nearshell"))]
        {
            let _ = (typist, conn);
            true
        }
    }

    /// Owners changed: each terminal takes the size of a viewer that may type into it.
    #[cfg(feature = "nearshell")]
    pub(crate) fn resize_for_owners(&self, st: &mut State) {
        let ids: Vec<u32> = st.viewers.keys().copied().collect();
        for id in ids {
            self.apply_size(st, id);
        }
    }

    /// Whether the viewer on `conn`'s `channel` may type into its terminal.
    fn typing(&self, st: &State, conn: &Conn, channel: u32) -> bool {
        #[cfg(feature = "nearshell")]
        {
            if st.owners.is_empty() && conn.declared.get().is_none() {
                return true;
            }
            let id = st.viewers.iter().find_map(|(id, vs)| {
                vs.iter().any(|v| std::ptr::eq(Arc::as_ptr(&v.conn), conn) && v.channel == channel).then_some(*id)
            });
            id.is_some_and(|id| Self::may(&self.typist(st, id), conn))
        }
        #[cfg(not(feature = "nearshell"))]
        {
            let _ = (st, conn, channel);
            true
        }
    }

    pub fn viewer_input(&self, conn: &Arc<Conn>, channel: u32, bytes: &[u8], automatic: bool) {
        let mut st = self.lock();
        if !self.typing(&st, conn, channel) {
            return;
        }
        let id = if automatic {
            Self::viewer(&mut st, conn, channel).filter(|(_, v)| !v.observe).map(|(id, _)| id)
        } else {
            self.touch(&mut st, conn, channel, |_| {})
        };
        if let Some(id) = id {
            // Only this machine's user may type into an item a device gets back.
            #[cfg(feature = "nearshell")]
            if !automatic {
                crate::api::layout::used(self, &mut st, id);
            }
            let answered = Self::viewer(&mut st, conn, channel).unwrap().1.answers.feed(bytes);
            let mut now = Vec::new();
            let mut from = 0;
            // Insert at the complete answer, before any trailing unfinished APC.
            // Queue both through the gate so expiry cannot overtake them.
            for (end, query) in answered {
                now.extend(st.gates.entry(id).or_default().viewer(&bytes[from..end], !automatic));
                let waited = st.relays.get_mut(&id).map(|r| r.answered(&[(end, query)])).unwrap_or_default();
                now.extend(st.gates.entry(id).or_default().viewer(&waited, false));
                from = end;
            }
            now.extend(st.gates.entry(id).or_default().viewer(&bytes[from..], !automatic));
            if let Some(link) = st.link(id) {
                link.input(id, &now);
            }
        }
    }

    pub fn viewer_resize(&self, conn: &Arc<Conn>, channel: u32, cols: u16, rows: u16) {
        let mut st = self.lock();
        // Kept for when it may size the terminal.
        if !self.typing(&st, conn, channel) {
            let Some((id, v)) = Self::viewer(&mut st, conn, channel) else { return };
            v.size = (cols, rows);
            // A marked viewer may already have resized its own screen and
            // wait for a paint at the new size. The terminal keeps the size
            // it has, so a paint at that size is what this viewer gets.
            let marked = v.marks && !v.observe;
            let other = st.reg.terminals.get(&id).is_some_and(|t| (t.cols, t.rows) != (cols, rows));
            if marked && other && st.screens.contains_key(&id) {
                self.enqueue_paint(&st, id, conn, channel, 0, crate::paint::Reason::Resync, true, 0);
            }
            return;
        }
        self.touch(&mut st, conn, channel, |v| v.size = (cols, rows));
    }

    pub fn viewer_facts(&self, conn: &Arc<Conn>, channel: u32, display: Display) {
        let mut st = self.lock();
        let Some((id, v)) = Self::viewer(&mut st, conn, channel) else { return };
        v.display.palette = display.palette.clone().or(v.display.palette.take());
        v.display.dark = display.dark.or(v.display.dark);
        v.display.fg = display.fg.or(v.display.fg.take());
        v.display.bg = display.bg.or(v.display.bg.take());
        v.display.cursor = display.cursor.or(v.display.cursor.take());
        v.display.cell = display.cell.or(v.display.cell);
        let typist = self.typist(&st, id);
        let display = st.viewers[&id]
            .iter()
            .filter(|v| !v.observe && Self::may(&typist, &v.conn))
            .max_by_key(|v| v.active_at)
            .filter(|v| Arc::ptr_eq(&v.conn, conn) && v.channel == channel)
            .map(|v| v.display.clone());
        if let Some(display) = display {
            self.apply_display(&mut st, id, Some(&display));
        }
    }

    /// Focus changes count as activity, and reach programs that asked for them.
    pub fn viewer_focus(&self, conn: &Arc<Conn>, channel: u32, focused: bool) {
        let mut st = self.lock();
        if !self.typing(&st, conn, channel) {
            return;
        }
        let id = if focused {
            self.touch(&mut st, conn, channel, |_| {})
        } else {
            Self::viewer(&mut st, conn, channel).filter(|(_, v)| !v.observe).map(|(id, _)| id)
        };
        if let Some(id) = id
            && st.screens.get(&id).is_some_and(|s| s.dec_mode(1004))
            && let Some(link) = st.link(id)
        {
            link.input(id, if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    /// A viewer left (`channel` = None: the whole connection went away).
    pub fn detach(&self, conn: &Arc<Conn>, channel: Option<u32>) {
        self.part(conn, channel, channel.is_none());
    }

    /// Its viewers and event subscriptions leave as its input ends, and no new ones
    /// are let in; the replies it still has coming are kept (`detach` with
    /// None follows).
    pub fn leave(&self, conn: &Arc<Conn>) {
        self.part(conn, None, false);
    }

    fn part(&self, conn: &Arc<Conn>, channel: Option<u32>, closing: bool) {
        let mut st = self.lock();
        if closing {
            conn.begin_close(&st);
        } else if channel.is_none() {
            conn.end_input(&st);
        }
        self.unsubscribe(&mut st, conn, channel);
        let mut touched = Vec::new();
        for (id, vs) in st.viewers.iter_mut() {
            let mut typing_left = false;
            vs.retain(|v| {
                let leaves = Arc::ptr_eq(&v.conn, conn) && channel.is_none_or(|c| c == v.channel);
                typing_left |= leaves && !v.observe;
                !leaves
            });
            if typing_left {
                touched.push(*id);
            }
        }
        st.viewers.retain(|_, vs| !vs.is_empty());
        for id in touched {
            self.size_for(&mut st, id, Some(conn));
        }
        if closing {
            conn.end_close(&st);
        }
    }

    fn apply_size(&self, st: &mut State, id: u32) {
        self.size_for(st, id, None);
    }

    /// The most recently active typing viewer sets size and display facts;
    /// with none, the terminal runs headless, unless it is a device's
    /// (`keeps_size`). `left`: the connection whose viewer just left. Runs
    /// only for a terminal that has or just lost a viewer: one whose item
    /// becomes this machine's user's with none attached keeps the size it
    /// has until a viewer comes and leaves.
    fn size_for(&self, st: &mut State, id: u32, left: Option<&Conn>) {
        let typist = self.typist(st, id);
        let typing = |v: &&Viewer| !v.observe && Self::may(&typist, &v.conn);
        let leader = st.viewers.get(&id).and_then(|vs| vs.iter().filter(typing).max_by_key(|v| v.active_at));
        // Viewers that may not size it keep the size it has, headless or not.
        if leader.is_none() && st.viewers.get(&id).is_some_and(|vs| vs.iter().any(|v| !v.observe)) {
            return;
        }
        let (cols, rows) = leader.map_or_else(
            || {
                let (cols, rows) = self.headless();
                st.reg
                    .terminals
                    .get(&id)
                    .map_or((cols, rows), |rec| (rec.headless_cols.unwrap_or(cols), rec.headless_rows.unwrap_or(rows)))
            },
            |v| v.size,
        );
        let display = leader.map(|v| v.display.clone());
        let keeps = leader.is_none() && self.keeps_size(st, id, left);
        if !st.screens.contains_key(&id) {
            return;
        }
        self.apply_display(st, id, display.as_ref());
        if !keeps {
            self.set_size(st, id, cols, rows);
        }
    }

    /// Whether terminal `id`, with no viewer to size it, keeps the size it
    /// has: a device owns its item, and finds it at its own size again. So
    /// does one that went back because that device was away, until this
    /// machine's user sized it and left.
    fn keeps_size(&self, st: &State, id: u32, left: Option<&Conn>) -> bool {
        #[cfg(feature = "nearshell")]
        {
            let Some(t) = st.reg.terminals.get(&id) else { return false };
            let Some(item) = st.layout.doc.item_of(&self.info.id, &t.address) else { return false };
            let users = left.is_some_and(|conn| conn.declared.get().is_none());
            st.owners.owner(item).is_some() || (st.owners.lapsed_from(item).is_some() && !users)
        }
        #[cfg(not(feature = "nearshell"))]
        {
            let _ = (st, id, left);
            false
        }
    }

    /// Resizes a live terminal: its screen, its program and its viewers.
    pub(crate) fn set_size(&self, st: &mut State, id: u32, cols: u16, rows: u16) {
        let rec = st.reg.terminals.get_mut(&id).expect("live terminal");
        if (rec.cols, rec.rows) == (cols, rows) || cols == 0 || rows == 0 {
            return;
        }
        let screen = st.screens.get_mut(&id).expect("live screen");
        if crate::platform::PTY_HAS_SCREEN {
            screen.resize_console(cols, rows);
        } else {
            screen.resize(cols, rows);
        }
        rec.cols = cols;
        rec.rows = rows;
        if let Some(link) = st.link(id) {
            link.send(&proto::json_frame(proto::RESIZE, id, &proto::Size { cols, rows }));
        }
        let size = [cols.to_le_bytes(), rows.to_le_bytes()].concat();
        for v in st.viewers.get_mut(&id).into_iter().flatten().filter(|v| v.resize_notifications && !v.marks) {
            v.repaint_pending = true;
            v.conn.with(|out| out.resize(v.channel, &size));
        }
        self.save_soon();
        self.emit(st, "size", id, serde_json::json!({"cols": cols, "rows": rows}));
        for v in st.viewers.get(&id).into_iter().flatten().filter(|v| v.marks) {
            self.enqueue_paint(st, id, &v.conn, v.channel, 0, crate::paint::Reason::Resync, true, 0);
        }
    }

    /// Serialize only the latest grid, when a viewer has credit to receive it.
    pub fn prepare_repaints(&self, conn: &Arc<Conn>) {
        let mut st = self.lock();
        let ids: Vec<u32> = st.viewers.keys().copied().collect();
        for id in ids {
            self.queue_resize_paints(&mut st, id, Some(conn));
        }
    }

    /// On exit there will be no later writer pass over this screen.
    pub(crate) fn queue_resize_paints(&self, st: &mut State, id: u32, conn: Option<&Arc<Conn>>) {
        let ready = |v: &Viewer| {
            !v.marks
                && v.repaint_pending
                && conn.is_none_or(|conn| Arc::ptr_eq(&v.conn, conn) && conn.outbox().can_send(v.channel))
        };
        if !st.viewers.get(&id).into_iter().flatten().any(ready) {
            return;
        }
        let paint = first_paint(st, id, 0);
        let recovering = st.screens[&id].continuation().is_none();
        for v in st.viewers.get_mut(&id).into_iter().flatten().filter(|v| ready(v)) {
            v.conn.with(|out| {
                out.data(v.channel, &paint);
            });
            v.repaint_pending = false;
            v.recovering = recovering;
        }
    }

    fn apply_display(&self, st: &mut State, id: u32, display: Option<&Display>) {
        let answering = answering(st.viewers.get(&id), &self.typist(st, id));
        let State { screens, relays, .. } = st;
        let Some(screen) = screens.get_mut(&id) else { return };
        let before_colors = screen.default_colors();
        if let Some(d) = display
            && d.apply(screen).is_err()
        {
            for v in st.viewers.get(&id).into_iter().flatten() {
                v.conn.with(|out| out.close(v.channel, br#"{"reason":"display_failed"}"#));
            }
            return;
        }
        let colors_changed = screen.default_colors() != before_colors;
        // Display changes can notify an idle program, even without a resize or output.
        // In order behind a viewer's image answer; only output begins a wait.
        let (replies, _) = relays.entry(id).or_default().take_replies(screen, answering);
        let replies = ordered_replies(st.gates.entry(id).or_default(), &replies);
        if let Some(link) = st.link(id) {
            link.input(id, &replies);
        }
        if colors_changed {
            for v in st.viewers.get(&id).into_iter().flatten().filter(|v| v.marks) {
                self.enqueue_paint(st, id, &v.conn, v.channel, 0, crate::paint::Reason::Resync, true, 0);
            }
        }
    }
}

/// DA1 must follow already queued viewer answers, even after their relay wait ended.
/// Prompt queries and other screen replies remain immediate.
fn ordered_replies(gate: &mut crate::input::Gate, replies: &[u8]) -> Vec<u8> {
    let mut now = Vec::with_capacity(replies.len());
    let mut i = 0;
    while i < replies.len() {
        if let Some(n) = crate::relay::da1_len(&replies[i..]) {
            now.extend(gate.viewer(&replies[i..i + n], false));
            i += n;
        } else {
            now.push(replies[i]);
            i += 1;
        }
    }
    now
}

/// Whether a viewer could answer an image: observers' replies never reach the program.
fn answering(viewers: Option<&Vec<Viewer>>, typist: &Option<Option<String>>) -> bool {
    viewers.is_some_and(|vs| vs.iter().any(|v| !v.observe && Core::may(typist, &v.conn)))
}

/// The screen, then the latest 7501 report of every record and whether the
/// program wants win32 key events (both pass through to viewers, so a new one
/// must see them too; a viewer repainted after falling behind gets the mode
/// either way).
pub(crate) fn first_paint(st: &State, id: u32, history: usize) -> Vec<u8> {
    #[cfg(test)]
    tests::PAINTS.with(|n| n.set(n.get() + 1));
    let screen = &st.screens[&id];
    let mut bytes = screen.paint(history);
    if cfg!(windows) && st.reg.terminals[&id].win32_keys() {
        // Both screens' kitty flags as the core's (the repaint sets only the active one's).
        bytes.splice(0..0, screen.repaint_kitty_keys());
    }
    let mut paint = paint_state(st, id, bytes);
    if let Some(continuation) = screen.continuation() {
        paint.extend(continuation);
    }
    paint
}

fn paint_state(st: &State, id: u32, screen: Vec<u8>) -> Vec<u8> {
    // A backlog may have ended in any parser state, not at an escape boundary.
    let mut paint = vec![0x18];
    paint.extend(screen);
    let t = &st.reg.terminals[&id];
    paint.extend(if t.win32_input { b"\x1b[?9001h" } else { b"\x1b[?9001l" });
    let root = t.status.iter().map(|s| ("", s));
    for (rid, status) in root.chain(t.records.iter().map(|(k, s)| (k.as_str(), s))) {
        paint.extend(status.encode(rid).as_bytes());
    }
    paint
}

impl Core {
    /// All synthetic output enters the very same ordered viewer queue here.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue_paint(
        &self,
        st: &State,
        id: u32,
        conn: &Arc<Conn>,
        channel: u32,
        history: usize,
        reason: crate::paint::Reason,
        replace: bool,
        loss: u64,
    ) {
        let viewer =
            st.viewers.get(&id).into_iter().flatten().find(|v| Arc::ptr_eq(&v.conn, conn) && v.channel == channel);
        let marks = viewer.is_some_and(|v| v.marks);
        // All marked synthetic paints (resize, facts, overflow, stitch and
        // restore) replay the same bounded history as attach. Unmarked streams
        // retain their upstream screen-only resync behavior.
        let history = viewer.filter(|v| v.marks).map_or(history, |v| v.history);
        // New viewers participate in size selection before their stream opens.
        if !conn.outbox().has_stream(channel) {
            return;
        }
        match crate::paint::Source::capture(st, id, history, marks, &self.paint_budget, &self.paint_metrics) {
            Ok(source) => {
                conn.with(|out| out.enqueue_paint(channel, source, Arc::downgrade(conn), reason, replace, loss))
            }
            Err(_) => conn.with(|out| out.close(channel, br#"{"reason":"paint_limit"}"#)),
        }
    }
    /// Called without the Outbox lock. Lock order is always State -> Outbox.
    pub(crate) fn prepare_paints(&self, conn: &Arc<Conn>) -> bool {
        let st = self.lock();
        let mut prepared = false;
        for (id, viewers) in &st.viewers {
            if st.stitching.contains(id) {
                continue;
            }
            for v in viewers.iter().filter(|v| v.marks && Arc::ptr_eq(&v.conn, conn)) {
                if conn.outbox().paint_ready(v.channel) {
                    self.enqueue_paint(&st, *id, conn, v.channel, 0, crate::paint::Reason::Resync, false, 0);
                    prepared = true;
                }
            }
        }
        prepared
    }
    pub(crate) fn stitch_paints(&self, st: &mut State, id: u32) {
        let targets: Vec<_> = st
            .viewers
            .get_mut(&id)
            .into_iter()
            .flatten()
            .filter(|v| v.marks)
            .map(|v| (v.conn.clone(), v.channel, v.marks, std::mem::take(&mut v.suppressed)))
            .collect();
        for (conn, ch, marks, loss) in targets {
            self.enqueue_paint(st, id, &conn, ch, 0, crate::paint::Reason::Stitch, marks, loss);
        }
    }
    /// Freeze the final baseline before the canonical screen is removed. A
    /// deferred retry must not depend on a live terminal after program exit.
    pub(crate) fn complete_paints(&self, st: &State, id: u32) {
        if !st.screens.contains_key(&id) {
            return;
        }
        for v in st.viewers.get(&id).into_iter().flatten().filter(|v| v.marks) {
            if v.suppressed > 0 || v.conn.outbox().needs_paint(v.channel) {
                self.enqueue_paint(st, id, &v.conn, v.channel, 0, crate::paint::Reason::Resync, true, v.suppressed);
            }
        }
    }
}
