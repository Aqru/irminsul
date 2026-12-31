//! genshin-lab: what the player lets us read, in the words of the control file: `run stash`.
//!
//! The file belongs to somebody else and this process may have more rights than they do, so it can
//! only choose from a closed list. A part that is not named is not read, not only not shown.

/// Every part this build can read. A new one is off until the file names it.
const KNOWN: [&str; 4] = ["stash", "fights", "theater", "today"];

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Parts {
    pub stash: bool,
    /// Every fight, a file for each.
    pub fights: bool,
    /// The run of the Imaginarium Theater.
    pub theater: bool,
    /// Resin, commissions and the seasons.
    pub today: bool,
    /// Asked for, but this build does not know how. At most [`UNKNOWN`] of them.
    pub unknown: Vec<String>,
}

const UNKNOWN: usize = 4;

impl Parts {
    pub const STASH: Self = Self {
        stash: true,
        fights: false,
        theater: false,
        today: false,
        unknown: Vec::new(),
    };

    /// None: this is not an order at all, half a file for example. Nothing changes.
    pub fn read(text: &str) -> Option<Self> {
        let mut words = text.split_ascii_whitespace();
        if words.next() != Some("run") {
            return None;
        }
        let words: Vec<_> = words.collect();
        // A dashboard from before the settings writes only this, and only while the stash is on.
        if words.is_empty() {
            return Some(Self::STASH);
        }
        let mut unknown: Vec<String> = words
            .iter()
            .filter(|w| !KNOWN.contains(w) && w.bytes().all(|b| b.is_ascii_lowercase()))
            .map(ToString::to_string)
            .collect();
        unknown.truncate(UNKNOWN);
        Some(Self {
            stash: words.contains(&"stash"),
            fights: words.contains(&"fights"),
            theater: words.contains(&"theater"),
            today: words.contains(&"today"),
            unknown,
        })
    }

    pub fn names(&self) -> Vec<&'static str> {
        let on = [self.stash, self.fights, self.theater, self.today];
        KNOWN
            .into_iter()
            .zip(on)
            .filter_map(|(name, on)| on.then_some(name))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.names().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_named() {
        assert_eq!(Parts::read("run stash\n"), Some(Parts::STASH));
        assert_eq!(Parts::read("run"), Some(Parts::STASH), "an older dashboard");
        let more = Parts::read("run tomorrow stash").unwrap();
        assert!(more.stash);
        assert_eq!(more.unknown, ["tomorrow"]);
        let other = Parts::read("run tomorrow").unwrap();
        assert!(other.is_empty(), "the stash was not asked for");
        let fights = Parts::read("run fights").unwrap();
        assert!(fights.fights && !fights.stash);
        assert_eq!(fights.names(), ["fights"]);
        let theater = Parts::read("run theater").unwrap();
        assert!(theater.theater && !theater.stash && !theater.fights);
        assert_eq!(theater.names(), ["theater"]);
        let today = Parts::read("run today").unwrap();
        assert!(today.today && !today.stash);
        assert_eq!(today.names(), ["today"]);
    }

    #[test]
    fn garbage_changes_nothing() {
        for text in ["", "ru", "RUN stash", "runstash", "stash", "\0\0\0"] {
            assert_eq!(Parts::read(text), None, "{text:?}");
        }
        let odd = Parts::read(r"run C:\x stash=1 ../a STASH a b c d e f").unwrap();
        assert!(odd.is_empty());
        assert_eq!(odd.unknown, ["a", "b", "c", "d"]);
    }
}
