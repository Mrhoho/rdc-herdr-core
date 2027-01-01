//! Who may type into each item of the list: this machine's own user unless a device
//! took it over. Kept in memory only: a core starts with every item its
//! user's, and a device takes one over again by hand. An item that went back
//! because its device was away is that device's again once it shows it, if
//! nobody used it meanwhile. Times are milliseconds on a clock that counts
//! sleep (`platform::clock_ms`).
use std::collections::{BTreeMap, HashMap};

/// How long (ms) a device that took an item over may be away before the
/// item goes back to this machine's user.
pub const AWAY: u64 = 30 * 60 * 1000;

#[derive(Default, Debug, Clone)]
pub struct Owners {
    /// Items a device owns; any other item is this machine's user's.
    items: HashMap<String, Owner>,
    /// Items that went back to this machine's user because their device was
    /// away, and that device. Nobody has typed into them or taken them since.
    lapsed: HashMap<String, String>,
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

#[derive(Debug, Clone)]
struct Seat {
    device: String,
    foreground: bool,
    /// Declared and nothing said since: it counts as in front, but if its
    /// first word is that it is in the background, it never was.
    arriving: bool,
}

impl Owners {
    /// The device that owns `item`; None: this machine's user.
    pub fn owner(&self, item: &str) -> Option<&str> {
        self.items.get(item).map(|o| o.device.as_str())
    }

    /// Connections seated for a device.
    #[cfg(test)]
    pub fn seats(&self) -> usize {
        self.seats.len()
    }

    /// No device owns anything.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Whether any item is a device's again once it shows it.
    pub fn any_lapsed(&self) -> bool {
        !self.lapsed.is_empty()
    }

    /// The device `item` went back from, if it is that device's again once it shows it.
    pub fn lapsed_from(&self, item: &str) -> Option<&str> {
        self.lapsed.get(item).map(String::as_str)
    }

    /// The items that are `device`'s again once it shows them.
    pub fn returns(&self, device: &str) -> Vec<String> {
        let mut items: Vec<String> = self.lapsed.iter().filter(|(_, d)| *d == device).map(|(s, _)| s.clone()).collect();
        items.sort();
        items
    }

    /// The device on `seat` shows `item`, which went back from it while it
    /// was away: its again. Not for a connection in the background. Whether it is.
    pub fn give_back(&mut self, item: &str, seat: u64, now: u64) -> bool {
        let Some(device) = self.seats.get(&seat).filter(|s| s.foreground).map(|s| s.device.clone()) else {
            return false;
        };
        if self.lapsed_from(item) != Some(device.as_str()) {
            return false;
        }
        self.arrived(seat);
        self.take(item, Some(&device), now)
    }

    /// This machine's user typed into `item`: it stays theirs. Whether a
    /// device would have had it back.
    pub fn used(&mut self, item: &str) -> bool {
        self.lapsed.remove(item).is_some()
    }

    /// A pane of `source` moved into `item`. A device gets back only what it
    /// had: where the two did not go back from the same one, `item` stays
    /// this machine's user's.
    pub fn joined(&mut self, source: &str, item: &str) {
        if self.lapsed.get(source) != self.lapsed.get(item) {
            self.lapsed.remove(item);
        }
    }

    /// Each owned item and its device.
    pub fn list(&self) -> BTreeMap<String, String> {
        self.items.iter().map(|(s, o)| (s.clone(), o.device.clone())).collect()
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
        for o in self.items.values_mut().filter(|o| o.device == device) {
            o.left_before = None;
        }
    }

    /// `item` becomes `device`'s (None: this machine's user's). Whether its owner changed.
    pub fn take(&mut self, item: &str, device: Option<&str>, now: u64) -> bool {
        let before = self.owner(item).map(String::from);
        self.lapsed.remove(item);
        match device {
            None => {
                self.items.remove(item);
            }
            Some(d) if before.as_deref() != Some(d) => {
                self.items.insert(item.into(), Owner { device: d.into(), left_at: None, left_before: None });
            }
            Some(_) => {}
        }
        self.settle(now);
        before.as_deref() != device
    }

    /// `new` was split off `item`: its owner's too, away as long as with
    /// `item`, or given back to the same device.
    pub fn inherit(&mut self, item: &str, new: &str) {
        match self.items.get(item).cloned() {
            Some(owner) => self.items.insert(new.into(), owner),
            None => self.items.remove(new),
        };
        match self.lapsed.get(item).cloned() {
            Some(device) => self.lapsed.insert(new.into(), device),
            None => self.lapsed.remove(new),
        };
    }

    /// Every item `device` owns goes back to this machine's user: it may no
    /// longer connect, and gets nothing back. Whether any did.
    pub fn release(&mut self, device: &str) -> bool {
        self.lapsed.retain(|_, d| d != device);
        let before = self.items.len();
        self.items.retain(|_, o| o.device != device);
        self.items.len() != before
    }

    /// Forgets items that are gone. Whether any were owned.
    pub fn keep(&mut self, exists: impl Fn(&str) -> bool) -> bool {
        self.lapsed.retain(|s, _| exists(s));
        let before = self.items.len();
        self.items.retain(|s, _| exists(s));
        self.items.len() != before
    }

    /// Items whose device has been away for `AWAY` go back to this
    /// machine's user, until it shows them again. Whether any did.
    pub fn expire(&mut self, now: u64) -> bool {
        let before = self.items.len();
        let away = self.away.unwrap_or(AWAY);
        let Owners { items, lapsed, .. } = self;
        items.retain(|s, o| {
            let here = o.left_at.is_none_or(|at| now < at + away);
            if !here {
                lapsed.insert(s.clone(), o.device.clone());
            }
            here
        });
        self.items.len() != before
    }

    /// When the next item goes back, if a device is away.
    pub fn next_expiry(&self) -> Option<u64> {
        self.items.values().filter_map(|o| o.left_at).min().map(|at| at + self.away.unwrap_or(AWAY))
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
        let Owners { items, seats, .. } = self;
        for o in items.values_mut() {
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
    fn an_item_goes_back_once_its_device_has_been_away_long_enough() {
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
    fn a_device_that_takes_an_item_without_a_connection_is_away_at_once() {
        let t0 = 1_000;
        let mut o = Owners::default();
        o.take("s", Some("p"), t0);
        assert_eq!(o.next_expiry(), Some(t0 + AWAY));
        assert!(o.take("s", None, t0));
        assert!(o.is_empty());
    }

    #[test]
    fn released_devices_and_gone_items_own_nothing() {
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

    #[test]
    fn what_is_split_off_an_item_has_its_owner_and_its_time_away() {
        let t0 = 1_000;
        let mut o = Owners::default();
        let phone = o.seat("p", t0);
        o.take("a", Some("p"), t0);
        o.leave(phone, t0 + 5);
        o.inherit("a", "b");
        assert_eq!(o.owner("b"), Some("p"));
        assert!(!o.expire(t0 + 4 + AWAY));
        assert!(o.expire(t0 + 5 + AWAY));
        assert!(o.is_empty());
        // Off this machine's user's: its user's.
        o.inherit("c", "d");
        assert_eq!(o.owner("d"), None);
    }

    /// `p` took "s" and was away long enough; then a connection of it in front.
    fn lapsed() -> (Owners, u64, u64) {
        let t0 = 1_000;
        let mut o = Owners::default();
        o.take("s", Some("p"), t0);
        assert!(o.expire(t0 + AWAY));
        assert_eq!((o.owner("s"), o.lapsed_from("s")), (None, Some("p")));
        let now = t0 + AWAY + 5;
        let phone = o.seat("p", now);
        assert_eq!(o.owner("s"), None, "connecting alone brings nothing back");
        (o, phone, now)
    }

    #[test]
    fn a_lapsed_item_is_its_devices_again_once_it_shows_it() {
        let (mut o, phone, now) = lapsed();
        assert_eq!(o.returns("p"), ["s"]);
        assert!(o.returns("q").is_empty());
        let other = o.seat("q", now);
        assert!(!o.give_back("s", other, now), "another device");
        assert!(o.give_back("s", phone, now));
        assert_eq!((o.owner("s"), o.lapsed_from("s"), o.next_expiry()), (Some("p"), None, None));
        assert!(!o.give_back("s", phone, now), "already its");
        // Away again, it goes back again.
        o.leave(phone, now + 1);
        assert!(o.expire(now + 1 + AWAY));
        assert_eq!(o.returns("p"), ["s"]);
    }

    #[test]
    fn a_connection_in_the_background_gets_nothing_back() {
        let (mut o, phone, now) = lapsed();
        o.background_from_arrival(phone, now);
        assert!(!o.give_back("s", phone, now));
        o.presence(phone, true, now);
        assert!(o.give_back("s", phone, now));
    }

    #[test]
    fn an_item_used_taken_released_or_gone_is_not_given_back() {
        let refused = |what: &str, f: &dyn Fn(&mut Owners, u64)| {
            let (mut o, phone, now) = lapsed();
            f(&mut o, now);
            assert!(!o.give_back("s", phone, now), "{what}");
            assert!(o.returns("p").is_empty(), "{what}");
        };
        refused("typed into", &|o, _| assert!(o.used("s") && !o.used("s")));
        refused("taken by this machine's user", &|o, now| assert!(!o.take("s", None, now), "theirs already"));
        refused("taken by another device", &|o, now| assert!(o.take("s", Some("q"), now)));
        refused("its pairing released", &|o, _| assert!(!o.release("p"), "it owned nothing"));
        refused("gone", &|o, _| assert!(!o.keep(|_| false)));
    }

    #[test]
    fn what_leaves_or_joins_a_lapsed_item() {
        let (mut o, phone, now) = lapsed();
        // Split off: given back to the same device, each once it shows it.
        o.inherit("s", "t");
        assert_eq!(o.returns("p"), ["s", "t"]);
        o.joined("t", "s");
        assert_eq!(o.returns("p"), ["s", "t"], "both went back from it");
        // A pane it never had would go with "s".
        o.joined("mine", "s");
        assert_eq!(o.returns("p"), ["t"]);
        assert!(o.give_back("t", phone, now) && !o.give_back("s", phone, now));
        // Off this machine's user's: nobody gets it back.
        o.inherit("mine", "t2");
        assert_eq!(o.lapsed_from("t2"), None);
    }
}
