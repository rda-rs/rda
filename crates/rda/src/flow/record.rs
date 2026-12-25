//! The saved state of one flow instance and its byte form.
//!
//! The record is written to the store's key-value role after every step
//! that changes it, with a compare-and-set on the entry's version. Its
//! form is a small hand-written binary layout (the library has no serde
//! derive), versioned by its first byte so a later release can read
//! older records.

use rda_base::time::Wall;
use rda_base::trace::TraceContext;
use rda_model::id::{ChannelId, MessageId, UserId};

/// The first byte of every record this release writes. Format 2 added the
/// trace context of the start after the journal, format 3 what follows it
/// (from [`Record::shown`] on); both older formats are still read.
const FORMAT: u8 = 3;

/// The format of records written before [`Record::shown`] was kept.
const FORMAT_2: u8 = 2;

/// The format of records written before trace contexts were kept.
const FORMAT_1: u8 = 1;

/// The most steps one instance may record. Replay runs the whole flow on
/// every turn, so the journal stays small.
pub(crate) const MAX_STEPS: usize = 32;

/// The most bytes the recorded step results may take together.
pub(crate) const MAX_JOURNAL_BYTES: usize = 64 * 1024;

/// Where an instance is in its life.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// Waiting for the answer to a prompt.
    Running,
    /// Ended by [`Flow::finish`](super::Flow::finish) or by returning.
    Finished,
    /// Ended because nobody answered in time.
    TimedOut,
    /// Ended by an error, or because its code changed incompatibly.
    Failed,
}

/// What kind of step a journal entry or prompt is.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum StepKind {
    /// A side effect run once ([`Flow::once`](super::Flow::once)).
    Once,
    /// A message with components, answered by a click or a select.
    Ask,
    /// A modal, answered by its submission.
    Modal,
}

/// One recorded step: its key, kind and result (JSON).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) key: String,
    pub(crate) kind: StepKind,
    pub(crate) value: Vec<u8>,
}

/// The prompt an instance waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pending {
    pub(crate) key: String,
    pub(crate) kind: StepKind,
}

/// The saved state of one flow instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    /// The flow's registered name.
    pub(crate) name: String,
    /// The flow's version when the instance started.
    pub(crate) version: u32,
    /// The only user who may answer, or `None` for a shared flow.
    pub(crate) owner: Option<UserId>,
    pub(crate) status: Status,
    /// Counts the prompts shown. Custom IDs carry it, so a click on an
    /// older prompt is recognized as stale.
    pub(crate) turn: u32,
    /// When the instance times out unless answered: the idle deadline,
    /// never later than [`expires`](Self::expires). Without a pending
    /// prompt a run is working on the answer, and this is how long it holds
    /// the instance: afterwards it counts as dead (its process crashed), and
    /// the next click takes the instance over.
    pub(crate) deadline: Wall,
    /// When the instance times out at the latest.
    pub(crate) expires: Wall,
    /// The channel and message of the last prompt, for the timeout edit.
    pub(crate) channel: Option<ChannelId>,
    pub(crate) message: Option<MessageId>,
    /// The JSON input the flow was started with.
    pub(crate) input: Vec<u8>,
    pub(crate) pending: Option<Pending>,
    pub(crate) journal: Vec<Entry>,
    /// The trace context of the interaction that started the instance,
    /// which the steps of later turns link to; `None` for a start outside
    /// any trace and for records written before it was kept.
    pub(crate) trace: Option<TraceContext>,
    /// The number of the last prompt shown as a message, whose buttons the
    /// user still sees behind a modal; 0 before the first one and when it is
    /// not known.
    pub(crate) shown: u32,
    /// The number of the first modal whose submission answers the pending
    /// prompt: below [`turn`](Self::turn) when the modal was opened again.
    pub(crate) since: u32,
    /// Who gave the last answer by a click or a choice.
    pub(crate) answered_by: Option<UserId>,
    /// Whether the flow answers ephemerally, because the command that
    /// started it does.
    pub(crate) private: bool,
    /// Whether an action of a View started the flow and no prompt was sent
    /// yet: the clicked message is the View's, so the first message of the
    /// flow is one of its own.
    pub(crate) fresh: bool,
}

impl Record {
    /// The bytes of the recorded results.
    pub(crate) fn journal_bytes(&self) -> usize {
        self.journal
            .iter()
            .map(|entry| entry.key.len() + entry.value.len())
            .sum()
    }

    /// The record's byte form.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.input.len() + self.journal_bytes());
        out.push(FORMAT);
        put_bytes(&mut out, self.name.as_bytes());
        out.extend(self.version.to_be_bytes());
        out.extend(self.owner.map_or(0, UserId::get).to_be_bytes());
        out.push(match self.status {
            Status::Running => 0,
            Status::Finished => 1,
            Status::TimedOut => 2,
            Status::Failed => 3,
        });
        out.extend(self.turn.to_be_bytes());
        out.extend(self.deadline.as_unix_millis().to_be_bytes());
        out.extend(self.expires.as_unix_millis().to_be_bytes());
        out.extend(self.channel.map_or(0, ChannelId::get).to_be_bytes());
        out.extend(self.message.map_or(0, MessageId::get).to_be_bytes());
        put_bytes(&mut out, &self.input);
        match &self.pending {
            None => out.push(0),
            Some(pending) => {
                out.push(1);
                out.push(kind_byte(pending.kind));
                put_bytes(&mut out, pending.key.as_bytes());
            }
        }
        // At most MAX_STEPS entries, so the count fits a byte.
        out.push(u8::try_from(self.journal.len()).unwrap_or(u8::MAX));
        for entry in &self.journal {
            out.push(kind_byte(entry.kind));
            put_bytes(&mut out, entry.key.as_bytes());
            put_bytes(&mut out, &entry.value);
        }
        match self.trace {
            None => out.push(0),
            Some(trace) => {
                out.push(1);
                put_bytes(&mut out, trace.traceparent().as_bytes());
            }
        }
        out.extend(self.shown.to_be_bytes());
        out.extend(self.since.to_be_bytes());
        out.extend(self.answered_by.map_or(0, UserId::get).to_be_bytes());
        out.push(u8::from(self.private) | (u8::from(self.fresh) << 1));
        out
    }

    /// Reads a record written by [`encode`](Self::encode); `None` when
    /// the bytes are not one (another format, or damaged).
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut reader = Reader(bytes);
        let format = reader.byte()?;
        if ![FORMAT, FORMAT_2, FORMAT_1].contains(&format) {
            return None;
        }
        let name = reader.text()?;
        let version = u32::from_be_bytes(reader.array()?);
        let owner = UserId::new(u64::from_be_bytes(reader.array()?));
        let status = match reader.byte()? {
            0 => Status::Running,
            1 => Status::Finished,
            2 => Status::TimedOut,
            3 => Status::Failed,
            _ => return None,
        };
        let turn = u32::from_be_bytes(reader.array()?);
        let deadline = Wall::from_unix_millis(i64::from_be_bytes(reader.array()?));
        let expires = Wall::from_unix_millis(i64::from_be_bytes(reader.array()?));
        let channel = ChannelId::new(u64::from_be_bytes(reader.array()?));
        let message = MessageId::new(u64::from_be_bytes(reader.array()?));
        let input = reader.bytes()?.to_vec();
        let pending = match reader.byte()? {
            0 => None,
            1 => {
                let kind = read_kind(reader.byte()?)?;
                Some(Pending {
                    kind,
                    key: reader.text()?,
                })
            }
            _ => return None,
        };
        let count = usize::from(reader.byte()?);
        let mut journal = Vec::with_capacity(count.min(MAX_STEPS));
        for _ in 0..count {
            let kind = read_kind(reader.byte()?)?;
            let key = reader.text()?;
            let value = reader.bytes()?.to_vec();
            journal.push(Entry { key, kind, value });
        }
        let trace = match format {
            FORMAT_1 => None,
            _ => match reader.byte()? {
                0 => None,
                // A value that does not parse only loses the link.
                1 => TraceContext::from_traceparent(&reader.text()?),
                _ => return None,
            },
        };
        let (shown, since, answered_by, flags) = if format == FORMAT {
            (
                u32::from_be_bytes(reader.array()?),
                u32::from_be_bytes(reader.array()?),
                UserId::new(u64::from_be_bytes(reader.array()?)),
                reader.byte()?,
            )
        } else {
            (0, turn, None, 0)
        };
        reader.0.is_empty().then_some(Self {
            name,
            version,
            owner,
            status,
            turn,
            deadline,
            expires,
            channel,
            message,
            input,
            pending,
            journal,
            trace,
            shown,
            since,
            answered_by,
            private: flags & 1 != 0,
            fresh: flags & 2 != 0,
        })
    }
}

fn kind_byte(kind: StepKind) -> u8 {
    match kind {
        StepKind::Once => 0,
        StepKind::Ask => 1,
        StepKind::Modal => 2,
    }
}

fn read_kind(byte: u8) -> Option<StepKind> {
    match byte {
        0 => Some(StepKind::Once),
        1 => Some(StepKind::Ask),
        2 => Some(StepKind::Modal),
        _ => None,
    }
}

/// Appends `bytes` with a 4-byte length in front.
fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    // Records are bounded far below 4 GiB by the journal limit.
    out.extend(u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// Reads the parts of a record front to back.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = u32::from_be_bytes(self.array()?);
        self.take(usize::try_from(len).ok()?)
    }

    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record {
            name: "ticket".to_owned(),
            version: 2,
            owner: UserId::new(42),
            status: Status::Running,
            turn: 3,
            deadline: Wall::from_unix_millis(1_800_000_000_000),
            expires: Wall::from_unix_millis(1_800_000_600_000),
            channel: ChannelId::new(10),
            message: None,
            input: b"{\"topic\":\"billing\"}".to_vec(),
            pending: Some(Pending {
                key: "detail".to_owned(),
                kind: StepKind::Modal,
            }),
            journal: vec![
                Entry {
                    key: "plan".to_owned(),
                    kind: StepKind::Ask,
                    value: b"[\"pro\",[]]".to_vec(),
                },
                Entry {
                    key: "create".to_owned(),
                    kind: StepKind::Once,
                    value: b"7".to_vec(),
                },
            ],
            trace: TraceContext::from_traceparent(
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            ),
            shown: 2,
            since: 3,
            answered_by: UserId::new(42),
            private: true,
            fresh: false,
        }
    }

    #[test]
    fn records_round_trip() {
        let record = record();
        assert_eq!(Record::decode(&record.encode()), Some(record.clone()));
        let ended = Record {
            owner: None,
            status: Status::TimedOut,
            message: MessageId::new(900),
            pending: None,
            journal: Vec::new(),
            trace: None,
            fresh: true,
            ..record
        };
        assert_eq!(Record::decode(&ended.encode()), Some(ended));
    }

    #[test]
    fn older_records_are_read_without_what_they_lack() {
        let record = Record {
            trace: None,
            shown: 0,
            answered_by: None,
            private: false,
            ..record()
        };
        // Format 2 ends after the trace context, format 1 before it.
        let mut old = record.encode();
        old.truncate(old.len() - 17);
        old[0] = FORMAT_2;
        assert_eq!(Record::decode(&old), Some(record.clone()));
        assert_eq!(old.pop(), Some(0));
        old[0] = FORMAT_1;
        assert_eq!(Record::decode(&old), Some(record));
    }

    #[test]
    fn damaged_records_are_refused() {
        let bytes = record().encode();
        assert_eq!(Record::decode(&bytes[..bytes.len() - 1]), None);
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(Record::decode(&longer), None);
        let mut other = bytes;
        other[0] = 9;
        assert_eq!(Record::decode(&other), None);
        assert_eq!(Record::decode(&[]), None);
    }

    /// What RDA 0.1.1 stored for [`record`], in format 2: without the
    /// fields from [`Record::shown`] on. Flows wait for days, so every
    /// released format stays readable, and its bytes stay here.
    const RELEASED_2: &[u8] = b"\
        \x02\
        \0\0\0\x06ticket\
        \0\0\0\x02\
        \0\0\0\0\0\0\0*\0\
        \0\0\0\x03\
        \0\0\x01\xa3\x18\\P\0\0\0\x01\xa3\x18ew\xc0\
        \0\0\0\0\0\0\0\n\0\0\0\0\0\0\0\0\
        \0\0\0\x13{\"topic\":\"billing\"}\
        \x01\x02\0\0\0\x06detail\
        \x02\
        \x01\0\0\0\x04plan\0\0\0\n[\"pro\",[]]\
        \0\0\0\0\x06create\0\0\0\x017\
        \x01\0\0\x00700-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

    /// [`record`] in today's format. When it changes, raise [`FORMAT`] and,
    /// if this one was released, keep its bytes beside the older ones.
    const TODAY: &[u8] = b"\
        \x03\
        \0\0\0\x06ticket\
        \0\0\0\x02\
        \0\0\0\0\0\0\0*\0\
        \0\0\0\x03\
        \0\0\x01\xa3\x18\\P\0\0\0\x01\xa3\x18ew\xc0\
        \0\0\0\0\0\0\0\n\0\0\0\0\0\0\0\0\
        \0\0\0\x13{\"topic\":\"billing\"}\
        \x01\x02\0\0\0\x06detail\
        \x02\
        \x01\0\0\0\x04plan\0\0\0\n[\"pro\",[]]\
        \0\0\0\0\x06create\0\0\0\x017\
        \x01\0\0\x00700-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01\
        \0\0\0\x02\
        \0\0\0\x03\
        \0\0\0\0\0\0\0*\
        \x01";

    #[test]
    fn records_of_released_versions_are_read() {
        let old = Record {
            shown: 0,
            since: 3,
            answered_by: None,
            private: false,
            ..record()
        };
        assert_eq!(Record::decode(RELEASED_2), Some(old));
        assert_eq!(Record::decode(TODAY), Some(record()));
        assert_eq!(record().encode(), TODAY);
    }
}
