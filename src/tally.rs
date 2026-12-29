//! genshin-lab: counts what the server sends in a form we do not read. Only numbers get to the log.
//!
//! A fork of Irminsul says that the server compresses a part of its messages and puts the length
//! before the compression into field 8 of the header, and that it bundles small messages into a big
//! one. We read neither, so a change of the stash may be missed without a trace. Before we take a
//! decoder from anybody, this shows how much there is of it in our own traffic.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use auto_artifactarium::GameCommand;

use crate::live::{Value, fields};

const LENGTH_FIELD: u32 = 8;
/// Between two lines in the log while the game goes on.
const STEP: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Default, Eq, PartialEq)]
struct Counts {
    messages: u32,
    /// The body is not a protobuf message, and the header has nothing unusual.
    unreadable: u32,
    /// The header has field 8.
    marked: u32,
    /// ... and it is above the length that came, as it has to be after a compression.
    marked_longer: u32,
    marked_unreadable: u32,
    /// ... and it came after the stash of the login, where our changes are.
    marked_later: u32,
    /// By command: a real bundle is one command, the rest only look like it (any map does).
    bundles: BTreeMap<u16, u32>,
    bundled: u32,
    /// Messages in bundles that name our items or characters.
    bundled_ours: u32,
    /// How often every field of the header is there: is it really 8?
    header: BTreeMap<u32, u32>,
}

#[derive(Default)]
pub struct Tally {
    counts: Counts,
    written_at: Option<Instant>,
}

impl Tally {
    pub fn on_login(&mut self, now: Instant) {
        self.write();
        self.counts = Counts::default();
        self.written_at = Some(now);
    }

    /// A message of the server. `later`: the stash of this login is here already; `ours`: does a
    /// message name our items or characters?
    pub fn on_command(
        &mut self,
        command: &GameCommand,
        later: bool,
        ours: impl FnMut(&[u8]) -> bool,
        now: Instant,
    ) {
        self.counts.add(command, later, ours);
        if now.duration_since(*self.written_at.get_or_insert(now)) >= STEP {
            self.write();
            self.written_at = Some(now);
        }
    }

    fn write(&self) {
        if self.counts.messages > 0 {
            tracing::info!("traffic since the login: {:?}", self.counts);
        }
    }
}

/// The program leaves: the last minutes count too.
impl Drop for Tally {
    fn drop(&mut self) {
        self.write();
    }
}

impl Counts {
    fn add(&mut self, command: &GameCommand, later: bool, mut ours: impl FnMut(&[u8]) -> bool) {
        // The packet starts with its own header, a separate message.
        let Some((header, body)) = command
            .proto_data
            .split_at_checked(usize::from(command.header_len))
        else {
            return;
        };
        self.messages += 1;
        let header = fields(header).unwrap_or_default();
        for (number, _) in &header {
            *self.header.entry(*number).or_default() += 1;
        }
        let length = header.iter().find_map(|(number, value)| match value {
            Value::Varint(length) if *number == LENGTH_FIELD => Some(*length),
            _ => None,
        });
        let content = fields(body);
        if let Some(length) = length {
            self.marked += 1;
            self.marked_longer += u32::from(length > body.len() as u64);
            self.marked_unreadable += u32::from(content.is_none());
            self.marked_later += u32::from(later);
        } else if content.is_none() {
            self.unreadable += 1;
        }
        if let Some(bundle) = content.as_deref().and_then(bundle) {
            *self.bundles.entry(command.command_id).or_default() += 1;
            self.bundled += bundle.len() as u32;
            self.bundled_ours += bundle.into_iter().map(|b| u32::from(ours(b))).sum::<u32>();
        }
    }
}

/// The messages inside a bundle: a list where everything is the number of a command and its body.
/// The numbers of the fields change with the version of the game, so only the form is looked at.
fn bundle<'a>(content: &[(u32, Value<'a>)]) -> Option<Vec<&'a [u8]>> {
    let mut bodies = Vec::new();
    let mut form = (None, None, None);
    for (list, value) in content {
        let Value::Bytes(entry) = value else {
            return None;
        };
        let (mut id, mut body) = (None, None);
        for (number, value) in fields(entry)? {
            match value {
                Value::Varint(command) if id.is_none() && (1..=0xffff).contains(&command) => {
                    id = Some(number);
                }
                Value::Bytes(bytes) if body.is_none() => body = Some((number, bytes)),
                _ => return None,
            }
        }
        let same = *form.0.get_or_insert(*list) == *list
            && *form.1.get_or_insert(id?) == id?
            && body.is_none_or(|(number, _)| *form.2.get_or_insert(number) == number);
        if !same {
            return None;
        }
        // A command without a body says all with its number.
        bodies.push(body.map_or(&[][..], |(_, bytes)| bytes));
    }
    // Without a single body it is a list of numbers, not of messages.
    form.2.map(|_| bodies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::tests::{Msg, m};

    fn command(header: Msg, body: Vec<u8>) -> GameCommand {
        GameCommand {
            command_id: 1,
            header_len: header.0.len() as u16,
            data_len: body.len() as u32,
            proto_data: [header.0, body].concat(),
        }
    }

    fn count(header: Msg, body: Vec<u8>) -> Counts {
        let mut counts = Counts::default();
        counts.add(&command(header, body), true, |body| {
            body == m().int(2, 77).0
        });
        counts
    }

    #[test]
    fn a_compressed_message() {
        let counts = count(m().int(6, 5).int(8, 900), vec![0xff; 40]);
        let expected = Counts {
            messages: 1,
            marked: 1,
            marked_longer: 1,
            marked_unreadable: 1,
            marked_later: 1,
            header: [(6, 1), (8, 1)].into(),
            ..Counts::default()
        };
        assert_eq!(counts, expected);
    }

    #[test]
    fn an_ordinary_message_is_only_a_message() {
        let counts = count(m().int(6, 5), m().int(1, 3).msg(4, m().int(1, 2)).0);
        let expected = Counts {
            messages: 1,
            header: [(6, 1)].into(),
            ..Counts::default()
        };
        assert_eq!(counts, expected);
        assert_eq!(count(m().int(6, 5), vec![0xff; 40]).unreadable, 1);
    }

    #[test]
    fn a_bundle() {
        let entry = |id, body: Msg| m().int(13, id).msg(6, body);
        let body = m()
            .msg(9, entry(500, m().int(2, 77)))
            .msg(9, entry(501, m().int(1, 1)))
            .msg(9, m().int(13, 502));
        let counts = count(m(), body.0);
        assert_eq!(
            (counts.bundles, counts.bundled, counts.bundled_ours),
            ([(1, 1)].into(), 3, 1)
        );
    }

    #[test]
    fn not_a_bundle() {
        let entry = m().int(13, 500).msg(6, m().int(1, 1));
        for body in [
            m(),
            m().int(9, 1),
            m().msg(9, m().int(13, 500)),
            m().msg(9, m().int(13, 70_000).msg(6, m().int(1, 1))),
            m().msg(9, Msg(entry.0.clone()))
                .msg(8, Msg(entry.0.clone())),
            m().msg(9, Msg(entry.0)).msg(9, m().int(12, 1).msg(6, m())),
        ] {
            assert_eq!(count(m(), body.0).bundles, BTreeMap::new());
        }
    }

    #[test]
    fn a_new_login_counts_from_zero() {
        let mut tally = Tally::default();
        let now = Instant::now();
        tally.on_command(&command(m(), vec![]), false, |_| false, now);
        assert_eq!(tally.counts.messages, 1);
        tally.on_login(now);
        assert_eq!(tally.counts, Counts::default());
    }
}
