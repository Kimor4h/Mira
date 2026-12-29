//! Single PNG or scoped clipboard file over the universalClipboard stream.
//! Never use a peer-provided path.
use super::*;
use crate::clipboard::{MAX_PNG, Pending, PendingFile, Picture};
use crate::{
    clipboard::files::FileData,
    clipboard_data::{MAX_FILE, kind},
};
use codec::{branch, checked_fields, media as record, node, tlv, value};
use std::sync::Arc;
#[cfg(test)]
mod tests;

const CHUNK: usize = 16 * 1024;
const MIME: &[u8] = b"image/png";
const OVERHEAD: usize = 4 + 12 + 16;

fn envelope(kind: u64, sequence: u8, extra: &[u8]) -> Vec<u8> {
    let item = [integer(1, sequence.into()).as_slice(), extra].concat();
    let control = inner(kind, 2 + kind as u32, &item);
    let payload = tlv(5, 0, &control);
    record(1, &payload)
}
fn parse(packet: &[u8], seq: u8) -> Result<(u64, &[u8])> {
    use wire::Field::{Bytes, Integer};
    let raw = codec::payload(packet)?;
    ensure!(raw.len() <= 1024, "oversized stream control");
    let outer = checked_fields(raw)?;
    let operation = value(&outer, 1)?;
    let tag = match (operation, outer.len()) {
        (1, 2) => 3,
        (3, 2) => 5,
        (4, 2) => 6,
        (5, 2) => 7,
        _ => bail!("unexpected stream message"),
    };
    let content = nested(raw, &[tag])?;
    let attributes = checked_fields(content)?;
    ensure!(value(&attributes, 1)? == seq as u64, "expired offer");
    let valid = attributes.iter().all(|field| {
        matches!(
            (operation, field),
            (_, Integer(1, _)) | (3..=5, Integer(2, 0)) | (5, Integer(3, 0)) | (3, Bytes(3, _))
        )
    });
    ensure!(valid, "invalid stream status or item");
    Ok((operation, content))
}

struct Info {
    name: Vec<u8>,
    size: usize,
}
impl Info {
    fn parse(body: &[u8], file: Option<&str>) -> Result<Self> {
        let list = nested(body, &[3])?;
        let index = checked_fields(list)?;
        ensure!(
            value(&index, 1)? == 0 && index.len() <= 2,
            "unexpected file index"
        );
        let entry = nested(list, &[2])?;
        let attributes = checked_fields(entry)?;
        let size = usize::try_from(value(&attributes, 2)?)?;
        let name = nested(entry, &[1])?;
        ensure!(attributes.len() == 2, "unexpected file metadata");
        let (matches, limit, reason) = match file {
            Some(expected) => (
                name == expected.as_bytes() && kind(expected).is_some(),
                MAX_FILE,
                "invalid file metadata",
            ),
            None => (
                crate::clipboard_data::png_name(name),
                MAX_PNG,
                "invalid PNG metadata",
            ),
        };
        ensure!(matches && (1..=limit).contains(&size), reason);
        Ok(Self {
            name: name.to_owned(),
            size,
        })
    }
    fn response(&self, seq: u8) -> Vec<u8> {
        let mut entry = message(1, &self.name);
        entry.extend(integer(2, self.size as u64));
        let list = inner(0, 2, &entry);
        envelope(3, seq, &message(3, &list))
    }
    fn mime(&self) -> &'static [u8] {
        std::str::from_utf8(&self.name)
            .ok()
            .and_then(kind)
            .map_or(MIME, |kind| kind.mime)
    }
    fn metadata<'a>(&'a self, size: &'a [u8; 8]) -> [(u16, &'a [u8]); 4] {
        [(4, size), (5, self.mime()), (5, &self.name), (5, &[])]
    }
    fn header(&self, id: u32) -> Vec<u8> {
        let size = (self.size as u64).to_be_bytes();
        let mut fields = Vec::new();
        for (tag, (kind, value)) in self.metadata(&size).into_iter().enumerate() {
            fields.extend(tlv(kind, tag as u16, value));
        }
        let mut detail = vec![0, 0];
        detail.extend(tlv(0x100, 0, &fields));
        event(id, 1, &detail)
    }
    fn check_header(&self, packet: &[u8]) -> Result<u32> {
        let (id, 1, detail) = parse_event(packet)? else {
            bail!("invalid stream header");
        };
        let mut body = detail
            .strip_prefix(&[0, 0])
            .context("invalid stream header")?;
        let mut fields = node(&mut body, 0x100, 0)?;
        ensure!(body.is_empty(), "stream metadata mismatch");
        let size = (self.size as u64).to_be_bytes();
        for (tag, (kind, expected)) in self.metadata(&size).into_iter().enumerate() {
            ensure!(
                node(&mut fields, kind, tag as u16)? == expected,
                "stream metadata mismatch"
            );
        }
        ensure!(fields.is_empty(), "stream metadata mismatch");
        Ok(id)
    }
}
fn event(id: u32, kind: u32, detail: &[u8]) -> Vec<u8> {
    let mut control = Vec::new();
    for (tag, number) in [(0, id), (1, kind)] {
        control.extend(tlv(3, tag, &number.to_be_bytes()));
    }
    control.extend(tlv(0x101, 2, detail));
    record(2, &control)
}
fn parse_event(packet: &[u8]) -> Result<(u32, u32, &[u8])> {
    let mut rest = branch(packet, 2)?;
    let mut pair = [0u32; 2];
    for (tag, value) in pair.iter_mut().enumerate() {
        *value = u32::from_be_bytes(node(&mut rest, 3, tag as u16)?.try_into()?);
    }
    let body = node(&mut rest, 0x101, 2)?;
    ensure!(rest.is_empty(), "invalid stream event");
    Ok((pair[0], pair[1], body))
}
fn data(id: u32, offset: usize, part: &[u8]) -> Vec<u8> {
    let mut block = tlv(3, 0, &id.to_be_bytes());
    block.extend(tlv(4, 1, &(offset as u64).to_be_bytes()));
    block.extend(tlv(3, 2, &(part.len() as u32).to_be_bytes()));
    block.extend(tlv(5, 3, part));
    record(3, &block)
}
fn append(packet: &[u8], id: u32, size: usize, out: &mut Vec<u8>) -> Result<()> {
    let mut block = branch(packet, 3)?;
    let offset = (out.len() as u64).to_be_bytes();
    if node(&mut block, 3, 0)? != id.to_be_bytes() || node(&mut block, 4, 1)? != offset {
        bail!("wrong file offset or stream");
    }
    let declared: [u8; 4] = node(&mut block, 3, 2)?.try_into()?;
    let payload = node(&mut block, 5, 3)?;
    let available = size.saturating_sub(out.len()).min(CHUNK);
    ensure!(
        block.is_empty()
            && (1..=available).contains(&payload.len())
            && payload.len() == u32::from_be_bytes(declared) as usize,
        "invalid file chunk"
    );
    out.extend_from_slice(payload);
    Ok(())
}

struct Channel<'a> {
    link: &'a mut Transport,
    key: &'a [u8],
    limit: usize,
}
impl Channel<'_> {
    fn send(&mut self, plain: Vec<u8>) -> Result<()> {
        let plain = Zeroizing::new(plain);
        let len = plain.len() + OVERHEAD;
        ensure!(len <= self.limit, "stream packet exceeds peer limit");
        let mut packet = vec![0x81, 0x04];
        packet.extend(u16::try_from(len)?.to_be_bytes());
        packet.extend(seal(self.key, &plain)?);
        self.link.send(&packet)
    }
}

enum State {
    Info,
    Accept(Info),
    Header(Info),
    Complete {
        id: u32,
        result: Option<Progress>,
        size: usize,
        until: Instant,
    },
    Receiving {
        id: u32,
        size: usize,
        bytes: Zeroizing<Vec<u8>>,
    },
    Staging {
        id: u32,
        size: usize,
        task: Pending<Option<PendingFile>>,
    },
    Decoding {
        id: u32,
        size: usize,
        task: Pending<Arc<Picture>>,
    },
    Offered {
        name: Vec<u8>,
        size: Option<usize>,
    },
    Preparing {
        name: Vec<u8>,
        size: Option<usize>,
        request: u64,
        task: Option<Pending<Option<Zeroizing<Vec<u8>>>>>,
    },
    Ready {
        id: u32,
        size: usize,
    },
    Recheck {
        id: u32,
        size: usize,
        task: Option<Pending<Option<Zeroizing<Vec<u8>>>>>,
    },
    Sending {
        id: u32,
        content: Zeroizing<Vec<u8>>,
        offset: usize,
    },
    Finishing {
        id: u32,
        size: usize,
    },
}

enum ContentPoll {
    Pending,
    Missing,
    Ready(Zeroizing<Vec<u8>>),
}

pub(super) struct Stream {
    seq: u8,
    // None selects the in-memory PNG path. A file must match the exact offer.
    file: Option<String>,
    state: State,
    progressed: bool,
}
impl Stream {
    pub(super) fn for_file(mut self, name: String) -> Self {
        self.file = Some(name);
        self
    }
    pub(super) fn metadata_accepted(&self) -> bool {
        matches!(self.state, State::Accept(_))
    }
    pub(super) fn is_file(&self) -> bool {
        self.file.is_some()
    }
    pub(super) fn took_progress(&mut self) -> bool {
        std::mem::take(&mut self.progressed)
    }
    fn poll_read(
        sync: &ClipboardSync,
        digest: [u8; 32],
        file: &Option<String>,
        task: &mut Option<Pending<Option<Zeroizing<Vec<u8>>>>>,
    ) -> Result<ContentPoll> {
        if task.is_none() {
            *task = Some(sync.start_read_content(digest, file.clone())?);
        }
        let Some(result) = task.as_mut().expect("task created above").poll() else {
            return Ok(ContentPoll::Pending);
        };
        *task = None;
        match result {
            Ok(Some(content)) => Ok(ContentPoll::Ready(content)),
            Ok(None) => Ok(ContentPoll::Missing),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(ContentPoll::Pending),
            Err(e) => Err(e.into()),
        }
    }
    pub(super) fn offer(seq: u8, name: Vec<u8>) -> Self {
        Self {
            file: None,
            seq,
            state: State::Offered { name, size: None },
            progressed: false,
        }
    }
    pub(super) fn fetch(seq: u8) -> Self {
        Self {
            seq,
            file: None,
            state: State::Info,
            progressed: false,
        }
    }
    pub(super) fn request(&self, link: &mut Transport, key: &[u8], limit: u32) -> Result<()> {
        Channel {
            link,
            key,
            limit: limit as usize,
        }
        .send(envelope(1, self.seq, &[]))
    }
    pub(super) fn poll(
        &mut self,
        link: &mut Transport,
        key: &[u8],
        limit: u32,
        packet: Option<&[u8]>,
        sync: &ClipboardSync,
        direction: &Direction,
    ) -> Result<Progress> {
        let mut ch = Channel {
            link,
            key,
            limit: limit as usize,
        };
        let seq = self.seq;
        self.progressed = false;
        // Some senders stop at the declared byte count, others send an empty
        // terminal chunk. Keep pumping KCP for the completion ACK and retries.
        if let State::Complete {
            id,
            result,
            size,
            until,
        } = &mut self.state
        {
            if let Some(packet) = packet {
                ensure!(
                    packet == data(*id, *size, &[]),
                    "unexpected data after stream"
                );
            }
            return Ok(if ch.link.drained() || Instant::now() >= *until {
                result.take().context("duplicate stream completion")?
            } else {
                Progress::Waiting
            });
        }
        if let State::Staging { id, size, task } = &mut self.state {
            if let Some(packet) = packet {
                ensure!(
                    packet == data(*id, *size, &[]),
                    "unexpected data after stream"
                );
            }
            if let Some(result) = task.poll() {
                let (id, size) = (*id, *size);
                self.progressed = true;
                match result {
                    Ok(Some(file)) => {
                        let accepted = sync.accepts_staged_file(&file);
                        ch.send(event(id, 3, &[255, 255]))?;
                        let result = if accepted {
                            Progress::File(file)
                        } else {
                            drop(file);
                            Progress::Done
                        };
                        self.state = State::Complete {
                            id,
                            result: Some(result),
                            size,
                            until: Instant::now() + Duration::from_secs(1),
                        };
                    }
                    Ok(None) => {
                        ch.send(event(id, 3, &[255, 255]))?;
                        self.state = State::Complete {
                            id,
                            result: Some(Progress::Done),
                            size,
                            until: Instant::now() + Duration::from_secs(1),
                        };
                    }
                    Err(error) if crate::clipboard::is_inbox_full(&error) => {
                        return Ok(Progress::InboxFull);
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            return Ok(Progress::Waiting);
        }
        if let State::Decoding { id, size, task } = &mut self.state {
            if let Some(packet) = packet {
                ensure!(
                    packet == data(*id, *size, &[]),
                    "unexpected data after stream"
                );
            }
            if let Some(result) = task.poll() {
                let (id, size) = (*id, *size);
                let picture = result?;
                self.progressed = true;
                ch.send(event(id, 3, &[255, 255]))?;
                self.state = State::Complete {
                    id,
                    result: Some(Progress::Image(picture, size)),
                    size,
                    until: Instant::now() + Duration::from_secs(1),
                };
            }
            return Ok(Progress::Waiting);
        }
        if let Some(packet) = packet {
            self.progressed = true;
            match &mut self.state {
                State::Info => {
                    let (kind, body) = parse(packet, seq)?;
                    ensure!(kind == 3, "missing stream metadata");
                    let info = Info::parse(body, self.file.as_deref())?;
                    ch.send(envelope(4, seq, &integer(2, 0)))?;
                    self.state = State::Accept(info);
                }
                // Some HyperOS senders skip the separate acceptance envelope
                // and acknowledge the request with the stream header itself.
                State::Accept(info) if branch(packet, 1).is_ok() => {
                    ensure!(parse(packet, seq)?.0 == 5, "content request not accepted");
                    self.state = State::Header(Info {
                        name: std::mem::take(&mut info.name),
                        size: info.size,
                    });
                }
                State::Accept(info) | State::Header(info) => {
                    let id = info.check_header(packet)?;
                    ch.send(event(id, 2, &[255, 255]))?;
                    self.state = State::Receiving {
                        id,
                        size: info.size,
                        bytes: Zeroizing::new(Vec::with_capacity(info.size)),
                    };
                }
                State::Receiving { id, size, bytes } => {
                    append(packet, *id, *size, bytes)?;
                    if bytes.len() == *size {
                        if self.file.is_some() {
                            let name = self.file.clone().expect("checked above");
                            let data = FileData {
                                name,
                                bytes: std::mem::take(bytes),
                            };
                            let task = sync.start_stage_file(data)?;
                            self.state = State::Staging {
                                id: *id,
                                size: *size,
                                task,
                            };
                        } else {
                            let task = sync.start_decode_image(std::mem::take(bytes))?;
                            self.state = State::Decoding {
                                id: *id,
                                size: *size,
                                task,
                            };
                        }
                    }
                }
                State::Offered { name, size } => {
                    let (request, _) = parse(packet, seq)?;
                    ensure!(
                        matches!(request, 1 | 4) && (size.is_none() || request == 4),
                        "invalid or repeated content request"
                    );
                    self.state = State::Preparing {
                        name: std::mem::take(name),
                        size: *size,
                        request,
                        task: None,
                    };
                }
                State::Ready { id, size } => {
                    ensure!(
                        parse_event(packet)? == (*id, 2, &[255, 255][..]),
                        "unexpected stream readiness"
                    );
                    self.state = State::Recheck {
                        id: *id,
                        size: *size,
                        task: None,
                    };
                }
                State::Finishing { id, size } => {
                    ensure!(
                        parse_event(packet)? == (*id, 3, &[255, 255][..]),
                        "transfer not completed"
                    );
                    return Ok(Progress::Sent(*size));
                }
                _ => bail!("out of order stream message"),
            }
        }
        // A peer can pause after receiving metadata. Only retain a body once
        // it is ready and we have verified the current selection once more.
        let read_due = matches!(self.state, State::Preparing { .. })
            || (matches!(self.state, State::Recheck { .. }) && ch.link.drained());
        if read_due {
            let Direction::Offer(digest) = direction else {
                bail!("unexpected stream direction")
            };
            let digest = *digest;
            let mut state = std::mem::replace(&mut self.state, State::Info);
            match &mut state {
                State::Preparing {
                    name,
                    size,
                    request,
                    task,
                } => match Self::poll_read(sync, digest, &self.file, task)? {
                    ContentPoll::Pending => {
                        self.state = state;
                    }
                    ContentPoll::Missing => return Ok(Progress::Done),
                    ContentPoll::Ready(content) => {
                        self.progressed = true;
                        ensure!(size.is_none_or(|n| n == content.len()), "content changed");
                        let info = Info {
                            name: std::mem::take(name),
                            size: content.len(),
                        };
                        if *request == 1 {
                            ch.send(info.response(seq))?;
                            self.state = State::Offered {
                                name: info.name,
                                size: Some(info.size),
                            };
                        } else {
                            let id = (u32::from_be_bytes(random()?) & 0x3fff_ffff) + 1;
                            ch.send(envelope(5, seq, &integer(2, 0)))?;
                            ch.send(info.header(id))?;
                            self.state = State::Ready {
                                id,
                                size: info.size,
                            };
                        }
                    }
                },
                State::Recheck { id, size, task } => {
                    match Self::poll_read(sync, digest, &self.file, task)? {
                        ContentPoll::Pending => self.state = state,
                        ContentPoll::Missing => return Ok(Progress::Done),
                        ContentPoll::Ready(content) => {
                            self.progressed = true;
                            ensure!(
                                *size == content.len(),
                                "content size changed before first chunk"
                            );
                            self.state = State::Sending {
                                id: *id,
                                content,
                                offset: 0,
                            };
                        }
                    }
                }
                _ => unreachable!("read_due only matches Preparing or Recheck"),
            }
        }
        if let State::Sending {
            id,
            content,
            offset,
        } = &mut self.state
        {
            let overhead = OVERHEAD + data(*id, 0, &[]).len();
            let capacity = ch.limit.saturating_sub(overhead).min(CHUNK);
            ensure!(capacity >= 256, "peer stream packet limit too small");
            for part in content[*offset..].chunks(capacity).take(4) {
                if !ch.link.can_send(overhead + part.len()) {
                    break;
                }
                ch.send(data(*id, *offset, part))?;
                *offset += part.len();
                self.progressed = true;
            }
            if *offset == content.len() && ch.link.can_send(overhead) {
                ch.send(data(*id, *offset, &[]))?;
                self.state = State::Finishing {
                    id: *id,
                    size: *offset,
                };
            }
        }
        Ok(Progress::Waiting)
    }
}
