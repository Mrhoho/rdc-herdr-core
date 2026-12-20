//! Who may type into each Space: this machine's own user unless a device
//! took it over. Kept in memory only: a core starts with every Space its
//! user's, and a device takes one over again by hand. Times are
//! milliseconds on a clock that counts sleep (`platform::clock_ms`).
use std::collections::{BTreeMap, HashMap};

/// How long (ms) a device that took a Space over may be away before the
/// Space goes back to this machine's user.
pub const AWAY: u64 = 30 * 60 * 1000;

#[derive(Default, Debug)]
pub struct Owners {
    /// Spaces a device owns; any other Space is this machine's user's.
    spaces: HashMap<String, Owner>,
    /// Each connection that declared a device, and whether it is in front.
    seats: HashMap<u64, Seat>,
    next_seat: u64,
    /// `AWAY` unless a test build shortened it.
    away: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
struct Owner {
    device: String,
    /// When it was last seen leaving: none of its connections in front.
    left_at: Option<u64>,
    /// Its `left_at` while only arriving connections are in front: what it
    /// stays if none of them turns out to have been in front.
    left_before: Option<u64>,
}

#[derive(Debug)]
struct Seat {
    device: String,
    foreground: bool,
    /// Declared and nothing said since: it counts as in front, but if its
    /// first word is that it is in the background, it never was.
    arriving: bool,
}

impl Owners {
    /// The device that owns `space`; None: this machine's user.
    pub fn owner(&self, space: &str) -> Option<&str> {
        self.spaces.get(space).map(|o| o.device.as_str())
    }

    /// No device owns anything.
    /// Connections seated for a device.
    #[cfg(test)]
    pub fn seats(&self) -> usize {
        self.seats.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spaces.is_empty()
    }

    /// Each owned Space and its device.
    pub fn list(&self) -> BTreeMap<String, String> {
        self.spaces.iter().map(|(s, o)| (s.clone(), o.device.clone())).collect()
    }

    /// A connection declared `device`; it starts in front.
    pub fn seat(&mut self, device: &str, now: u64) -> u64 {
        self.next_seat += 1;
        self.seats.insert(self.next_seat, Seat { device: device.into(), foreground: true, arriving: true });
        self.settle(now);
        self.next_seat
    }

    /// The connection went to the background or came back.
    pub fn presence(&mut self, seat: u64, foreground: bool, now: u64) {
        self.arrived(seat);
        if let Some(s) = self.seats.get_mut(&seat) {
            s.foreground = foreground;
        }
        self.settle(now);
    }

    /// The connection's first word after declaring: it is in the background
    /// (a short command, not someone at a screen). It was never in front, so
    /// its device's time away goes on from where it was.
    pub fn background_from_arrival(&mut self, seat: u64, now: u64) {
        if let Some(s) = self.seats.get_mut(&seat) {
            (s.foreground, s.arriving) = (false, false);
        }
        self.settle(now);
    }

    /// The connection is gone.
    pub fn leave(&mut self, seat: u64, now: u64) {
        self.arrived(seat);
        self.seats.remove(&seat);
        self.settle(now);
    }

    /// The seat's arrival counts: its device was back in front from then.
    fn arrived(&mut self, seat: u64) {
        let Some(s) = self.seats.get_mut(&seat).filter(|s| s.arriving) else { return };
        s.arriving = false;
        let device = s.device.clone();
        for o in self.spaces.values_mut().filter(|o| o.device == device) {
            o.left_before = None;
        }
    }

    /// `space` becomes `device`'s (None: this machine's user's). Whether its owner changed.
    pub fn take(&mut self, space: &str, device: Option<&str>, now: u64) -> bool {
        let before = self.owner(space).map(String::from);
        match device {
            None => {
                self.spaces.remove(space);
            }
            Some(d) if before.as_deref() != Some(d) => {
                self.spaces.insert(space.into(), Owner { device: d.into(), left_at: None, left_before: None });
            }
            Some(_) => {}
        }
        self.settle(now);
        before.as_deref() != device
    }

    /// Every Space `device` owns goes back to this machine's user: it may no
    /// longer connect. Whether any did.
    pub fn release(&mut self, device: &str) -> bool {
        let before = self.spaces.len();
        self.spaces.retain(|_, o| o.device != device);
        self.spaces.len() != before
    }

    /// Forgets Spaces that are gone. Whether any were owned.
    pub fn keep(&mut self, exists: impl Fn(&str) -> bool) -> bool {
        let before = self.spaces.len();
        self.spaces.retain(|s, _| exists(s));
        self.spaces.len() != before
    }

    /// Spaces whose device has been away for `AWAY` go back to this
    /// machine's user. Whether any did.
    pub fn expire(&mut self, now: u64) -> bool {
        let before = self.spaces.len();
        let away = self.away.unwrap_or(AWAY);
        self.spaces.retain(|_, o| o.left_at.is_none_or(|at| now < at + away));
        self.spaces.len() != before
    }

    /// When the next Space goes back, if a device is away.
    pub fn next_expiry(&self) -> Option<u64> {
        self.spaces.values().filter_map(|o| o.left_at).min().map(|at| at + self.away.unwrap_or(AWAY))
    }

    /// Test builds: a shorter time away than `AWAY`.
    #[cfg(feature = "nearshell-test")]
    pub fn set_away_for_tests(&mut self, ms: u64) {
        self.away = Some(ms);
    }

    /// An owner is away from the first moment none of its connections is in
    /// front; coming back to the front ends that. Arriving connections end
    /// it only for as long as they are in front, unless their arrival counts.
    fn settle(&mut self, now: u64) {
        let Owners { spaces, seats, .. } = self;
        for o in spaces.values_mut() {
            let front =
                |arriving: bool| seats.values().any(|s| s.foreground && s.arriving == arriving && s.device == o.device);
            if front(false) {
                (o.left_at, o.left_before) = (None, None);
            } else if front(true) {
                o.left_before = o.left_before.or(o.left_at.take());
            } else if o.left_at.is_none() {
                o.left_at = Some(o.left_before.take().unwrap_or(now));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_space_goes_back_once_its_device_has_been_away_long_enough() {
        let t0 = 1_000;
        let min = |m: u64| t0 + 60_000 * m;
        let mut o = Owners::default();
        let phone = o.seat("p", t0);
        assert!(o.take("s", Some("p"), t0));
        assert!(!o.take("s", Some("p"), t0), "already its");
        assert_eq!(o.next_expiry(), None, "in front");
        // Away from its first departure; going back again later does not restart it.
        o.presence(phone, false, min(1));
        let second = o.seat("p", min(2));
        assert_eq!(o.next_expiry(), None, "another connection of it is in front");
        o.leave(second, min(3));
        assert_eq!(o.next_expiry(), Some(min(3) + AWAY));
        o.presence(phone, false, min(10));
        assert_eq!(o.next_expiry(), Some(min(3) + AWAY), "only the first departure counts");
        assert!(!o.expire(min(32)));
        // Back in front: no longer away.
        o.presence(phone, true, min(32));
        assert!(!o.expire(min(60)));
        o.leave(phone, min(60));
        assert!(!o.expire(min(89)));
        assert!(o.expire(min(90)));
        assert_eq!(o.owner("s"), None);
    }

    #[test]
    fn a_connection_that_says_first_it_is_in_the_background_does_not_bring_its_device_back() {
        let t0 = 1_000;
        let min = |m: u64| t0 + 60_000 * m;
        let mut o = Owners::default();
        o.take("s", Some("p"), t0);
        assert_eq!(o.next_expiry(), Some(t0 + AWAY), "away from the start");
        // Short commands, one after the other and two at once: none restarts the clock.
        for m in [5, 10] {
            let cli = o.seat("p", min(m));
            assert_eq!(o.next_expiry(), None, "in front while it arrives");
            o.background_from_arrival(cli, min(m));
            assert_eq!(o.next_expiry(), Some(t0 + AWAY));
            o.leave(cli, min(m) + 50);
            assert_eq!(o.next_expiry(), Some(t0 + AWAY));
        }
        let (a, b) = (o.seat("p", min(12)), o.seat("p", min(12)));
        o.background_from_arrival(a, min(12));
        assert_eq!(o.next_expiry(), None, "the other one is still arriving");
        o.background_from_arrival(b, min(13));
        assert_eq!(o.next_expiry(), Some(t0 + AWAY));
        o.leave(a, min(14));
        o.leave(b, min(14));
        assert_eq!(o.next_expiry(), Some(t0 + AWAY));
        assert!(o.expire(min(30)));
    }

    #[test]
    fn an_arrival_counts_once_it_says_anything_else_or_leaves() {
        let t0 = 1_000;
        let min = |m: u64| t0 + 60_000 * m;
        // As before for an app: arriving and then reporting the background later.
        let mut o = Owners::default();
        o.take("s", Some("p"), t0);
        let app = o.seat("p", min(5));
        o.presence(app, false, min(6));
        assert_eq!(o.next_expiry(), Some(min(6) + AWAY));
        // Arriving and leaving without a word.
        let mut o = Owners::default();
        o.take("s", Some("p"), t0);
        let gone = o.seat("p", min(5));
        o.leave(gone, min(7));
        assert_eq!(o.next_expiry(), Some(min(7) + AWAY));
        // A short command while the app is in front: still in front.
        let mut o = Owners::default();
        let app = o.seat("p", t0);
        o.take("s", Some("p"), t0);
        let cli = o.seat("p", min(1));
        o.background_from_arrival(cli, min(1));
        o.leave(cli, min(2));
        assert_eq!(o.next_expiry(), None);
        o.leave(app, min(3));
        assert_eq!(o.next_expiry(), Some(min(3) + AWAY));
    }

    #[test]
    fn a_device_that_takes_a_space_without_a_connection_is_away_at_once() {
        let t0 = 1_000;
        let mut o = Owners::default();
        o.take("s", Some("p"), t0);
        assert_eq!(o.next_expiry(), Some(t0 + AWAY));
        assert!(o.take("s", None, t0));
        assert!(o.is_empty());
    }

    #[test]
    fn released_devices_and_gone_spaces_own_nothing() {
        let t0 = 1_000;
        let mut o = Owners::default();
        o.take("a", Some("p"), t0);
        o.take("b", Some("p"), t0);
        o.take("c", Some("q"), t0);
        assert!(o.release("p"));
        assert!(!o.release("p"));
        assert_eq!(o.list(), BTreeMap::from([("c".into(), "q".into())]));
        assert!(o.keep(|s| s != "c"));
        assert!(o.is_empty());
    }
}
