//! Terminals whose holder did not say in time what is in front of them: how
//! long their last sample stands, and what the log says of it.

use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;

/// How long a terminal's last sample stands while its holder does not answer.
/// A holder that is gone is not this case: its link breaks and its terminals
/// are lost at once. This is a holder alive and late. Its answers queue behind
/// the output it still has to hand over, so all the core shows of the terminal
/// is as old as the sample, and calling the foreground empty would end what
/// the program there is doing in everything that reads it. Ten seconds is ten
/// of the waits a round gives an answer: past a burst of output or a busy
/// machine, and a program that left meanwhile is shown no longer than that.
pub const STALE: Duration = Duration::from_secs(10);

/// Missing answers are logged at once, again when a sample goes stale, and
/// otherwise no more often than this.
const LOG_EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Unanswered {
    /// Since when each terminal has had no answer, and whether its sample was counted stale.
    since: HashMap<u32, (Instant, bool)>,
    /// Not logged yet: rounds with an answer missing, the most terminals
    /// missing one in a round, and samples that went stale.
    rounds: u64,
    most: usize,
    stale: u64,
    logged: Option<Instant>,
}

impl Unanswered {
    /// A round at `now` in which the holders of `missing` did not answer.
    /// Gives the terminals without an answer for `STALE` (nothing is known to
    /// be in front of them; the others keep their last sample), and a line
    /// for the log: counts only.
    pub fn round(&mut self, missing: &[u32], now: Instant) -> (Vec<u32>, Option<String>) {
        self.since.retain(|id, _| missing.contains(id));
        let (mut stale, mut news) = (Vec::new(), self.logged.is_none());
        for id in missing {
            let (since, counted) = self.since.entry(*id).or_insert((now, false));
            if now.duration_since(*since) >= STALE {
                stale.push(*id);
                if !std::mem::replace(counted, true) {
                    self.stale += 1;
                    news = true;
                }
            }
        }
        if !missing.is_empty() {
            self.rounds += 1;
            self.most = self.most.max(missing.len());
        }
        let due = news || self.logged.is_some_and(|at| now.duration_since(at) >= LOG_EVERY);
        let line = (self.rounds > 0 && due).then(|| {
            self.logged = Some(now);
            let (rounds, most, stale) =
                (std::mem::take(&mut self.rounds), std::mem::take(&mut self.most), std::mem::take(&mut self.stale));
            format!("core: foreground_unanswered rounds={rounds} terminals={most} stale={stale}")
        });
        (stale, line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_stands_until_stale_and_an_answer_starts_the_count_again() {
        let (mut u, start) = (Unanswered::default(), Instant::now());
        let at = |s: u64| start + Duration::from_secs(s);
        assert_eq!(u.round(&[1, 2], at(0)).0, [0u32; 0]);
        assert_eq!(u.round(&[1, 2], at(9)).0, [0u32; 0], "kept under the limit");
        assert_eq!(u.round(&[2], at(10)).0, [2], "1 answered; 2 is stale");
        assert_eq!(u.round(&[1, 2], at(11)).0, [2], "1 counts from its new miss");
        assert_eq!(u.round(&[1], at(21)).0, [1]);
        assert_eq!(u.round(&[], at(22)).0, [0u32; 0]);
    }

    #[test]
    fn the_log_says_when_it_starts_and_goes_stale_and_else_once_a_minute() {
        let (mut u, start) = (Unanswered::default(), Instant::now());
        let at = |s: u64| start + Duration::from_secs(s);
        assert_eq!(u.round(&[], at(0)).1, None, "nothing missing");
        let line = |rounds, terminals, stale| {
            Some(format!("core: foreground_unanswered rounds={rounds} terminals={terminals} stale={stale}"))
        };
        assert_eq!(u.round(&[1, 2, 3], at(1)).1, line(1, 3, 0), "at once");
        assert_eq!(u.round(&[1, 2], at(2)).1, None);
        assert_eq!(u.round(&[1], at(11)).1, line(2, 2, 1), "a sample went stale");
        assert_eq!(u.round(&[1], at(12)).1, None, "stale is said once");
        assert_eq!(u.round(&[], at(13)).1, None);
        assert_eq!(u.round(&[], at(70)).1, None, "not due");
        assert_eq!(u.round(&[], at(71)).1, line(1, 1, 0), "the rest, a minute after the last line");
        assert_eq!(u.round(&[], at(200)).1, None, "nothing to say");
        assert_eq!(u.round(&[4], at(201)).1, line(1, 1, 0), "due long ago: at once");
    }
}
