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
}

#[derive(Debug, Clone, PartialEq)]
struct Owner {
    device: String,
    /// When it was last seen leaving: none of its connections in front.
    left_at: Option<u64>,
}

#[derive(Debug)]
struct Seat {
    device: String,
    foreground: bool,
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
        self.seats.insert(self.next_seat, Seat { device: device.into(), foreground: true });
        self.settle(now);
        self.next_seat
    }

    /// The connection went to the background or came back.
    pub fn presence(&mut self, seat: u64, foreground: bool, now: u64) {
        if let Some(s) = self.seats.get_mut(&seat) {
            s.foreground = foreground;
        }
        self.settle(now);
    }

    /// The connection is gone.
    pub fn leave(&mut self, seat: u64, now: u64) {
        self.seats.remove(&seat);
        self.settle(now);
    }

    /// `space` becomes `device`'s (None: this machine's user's). Whether its owner changed.
    pub fn take(&mut self, space: &str, device: Option<&str>, now: u64) -> bool {
        let before = self.owner(space).map(String::from);
        match device {
            None => {
                self.spaces.remove(space);
            }
            Some(d) if before.as_deref() != Some(d) => {
                self.spaces.insert(space.into(), Owner { device: d.into(), left_at: None });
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
        self.spaces.retain(|_, o| o.left_at.is_none_or(|at| now < at + AWAY));
        self.spaces.len() != before
    }

    /// When the next Space goes back, if a device is away.
    pub fn next_expiry(&self) -> Option<u64> {
        self.spaces.values().filter_map(|o| o.left_at).min().map(|at| at + AWAY)
    }

    /// An owner is away from the first moment none of its connections is in
    /// front; coming back to the front ends that.
    fn settle(&mut self, now: u64) {
        let Owners { spaces, seats, .. } = self;
        for o in spaces.values_mut() {
            if seats.values().any(|s| s.foreground && s.device == o.device) {
                o.left_at = None;
            } else if o.left_at.is_none() {
                o.left_at = Some(now);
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
