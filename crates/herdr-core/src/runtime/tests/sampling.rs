//! A sampling round over a holder link the test answers for: what a
//! terminal's foreground is when its holder is late, silent or not there.

use super::*;

/// A terminal on a holder link the test answers for.
struct Sampled {
    core: Arc<Core>,
    root: PathBuf,
    id: u32,
    frames: mpsc::Receiver<Vec<u8>>,
    watch: crate::foreground::Watch,
}

impl Sampled {
    fn new() -> Sampled {
        let (core, root) = test_core();
        let (ids, frames) = on_link(&core, "slow", 1);
        Sampled { core, root, id: ids[0], frames, watch: Default::default() }
    }
    /// The holder's answer to every ask waited for: `pid` is in front.
    fn answer(&self, pid: i32) {
        for tx in self.core.lock().foreground.remove(&self.id).unwrap_or_default() {
            let _ = tx.send(proto::Foreground::front(pid));
        }
    }
    /// One round: answered with `pid` once it waits for its answers, or not at all.
    async fn round(&mut self, pid: Option<i32>) {
        let (core, id) = (self.core.clone(), self.id);
        let mut sampling = std::pin::pin!(core.sample_foregrounds(&mut self.watch));
        if std::future::poll_fn(|cx| std::task::Poll::Ready(sampling.as_mut().poll(cx).is_ready())).await {
            return;
        }
        for tx in pid.and_then(|_| core.lock().foreground.remove(&id)).unwrap_or_default() {
            let _ = tx.send(proto::Foreground::front(pid.unwrap()));
        }
        sampling.await;
    }
    /// How often the holder was asked since the last count.
    fn asks(&self) -> usize {
        self.frames.try_iter().filter(|f| f[0] == proto::FOREGROUND).count()
    }
    /// The pid the terminal has in front.
    fn front(&self) -> Option<i32> {
        self.core.lock().reg.terminals[&self.id].foreground.as_ref().map(|f| f.pid)
    }
    fn end(self) {
        drop(self.core);
        remove_root(&self.root);
    }
}

/// A holder slower than a round waits: its terminal keeps the last sample, a
/// late answer is taken the next round without asking again, and only a
/// sample past the stale limit is dropped. This process stands for the
/// program in front.
#[tokio::test(start_paused = true)]
async fn a_terminal_keeps_its_foreground_while_its_holder_is_late_until_the_sample_is_stale() {
    let mut s = Sampled::new();
    let me = std::process::id() as i32;
    s.round(Some(me)).await;
    assert_eq!((s.front(), s.asks()), (Some(me), 1));

    s.round(None).await;
    assert_eq!((s.front(), s.asks()), (Some(me), 1), "unanswered: the last sample stands");

    s.answer(-1); // after its round gave up: nothing is in front any more
    s.round(None).await;
    assert_eq!((s.front(), s.asks()), (None, 0), "the late answer, not asked again");

    s.round(Some(me)).await;
    assert_eq!((s.front(), s.asks()), (Some(me), 1));
    let silent = tokio::time::Instant::now();
    while s.front().is_some() {
        assert!(silent.elapsed() < Duration::from_secs(60), "never stale");
        s.round(None).await;
    }
    let stale = crate::foreground::unanswered::STALE;
    assert!((stale..=stale + Duration::from_secs(2)).contains(&silent.elapsed()), "{:?}", silent.elapsed());
    assert_eq!(s.core.lock().foreground[&s.id].len(), 1, "asks given up on are not kept");
    let line = |rounds, stale| format!("core: foreground_unanswered rounds={rounds} terminals=1 stale={stale}");
    assert_eq!(s.watch.logged, [line(1, 0), line(11, 1)], "the first missing answer, and the stale sample");

    s.asks();
    s.round(Some(me)).await;
    assert_eq!((s.front(), s.asks()), (Some(me), 1), "and known again once its holder answers");
    s.end();
}

/// A terminal with no holder to ask (a kept one waiting to start again, a
/// new one whose holder is not up) has nothing in front: it is not one whose
/// holder is silent, however long that lasts.
#[tokio::test(start_paused = true)]
async fn a_terminal_with_no_holder_has_nothing_in_front_and_is_not_counted_unanswered() {
    let mut s = Sampled::new();
    let me = std::process::id() as i32;
    s.round(Some(me)).await;
    assert_eq!(s.front(), Some(me));
    s.core.lock().reg.terminals.get_mut(&s.id).unwrap().holder = None;
    s.asks();
    for _ in 0..3 {
        s.round(None).await;
        assert_eq!((s.front(), s.asks()), (None, 0));
        tokio::time::advance(Duration::from_secs(6)).await;
    }
    assert_eq!(s.watch.logged, [""; 0]);
    assert!(s.core.lock().foreground.is_empty(), "and no ask is left waiting");
    s.end();
}

/// An answer is about the program that ran when its holder was asked: once
/// that ended (the terminal waits to start again, or already runs the next
/// one), an answer that came late does not bring its foreground back.
#[tokio::test(start_paused = true)]
async fn a_late_answer_about_a_program_that_ended_is_not_its_terminals_foreground() {
    let mut s = Sampled::new();
    let me = std::process::id() as i32;
    let program = |s: &Sampled, pid: u32| {
        let mut st = s.core.lock();
        let t = st.reg.terminals.get_mut(&s.id).unwrap();
        (t.keep, t.pid, t.holder) = (true, Some(pid), Some("slow".into()));
    };
    program(&s, 1);
    s.round(None).await;
    s.answer(me); // late, and then the program ends
    s.core.record_finish(&mut s.core.lock(), s.id, Exit { code: None, signal: Some(9) }, "holder_lost");
    assert!(s.core.lock().reg.terminals[&s.id].is_live(), "waiting to start again");
    s.round(None).await;
    assert_eq!(s.front(), None, "it ended");

    program(&s, 2);
    s.round(None).await;
    assert!(!s.core.lock().foreground[&s.id].is_empty());
    s.core.record_finish(&mut s.core.lock(), s.id, Exit { code: None, signal: Some(9) }, "holder_lost");
    assert!(!s.core.lock().foreground.contains_key(&s.id), "an ended program's asks are dropped");

    program(&s, 3);
    s.round(None).await;
    s.answer(me); // late: the next program runs already
    program(&s, 4);
    s.round(None).await;
    assert_eq!(s.front(), None, "about the program before");
    s.round(Some(me)).await;
    assert_eq!(s.front(), Some(me), "about this one");
    s.end();
}
