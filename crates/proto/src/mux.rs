//! Many connections over one byte stream: how the host reaches the agent of a Windows guest, which
//! has one virtio-serial port where other guests have a socket device.
//!
//! The host opens a channel to a port, as it would connect to a port of a socket device, and the
//! guest's side says yes or no to it. Each channel carries bytes both ways, and each direction ends
//! on its own, as a socket's does when it is shut down for writing. A side sends no more of a
//! channel than the other has room for ([`WINDOW`]), so that one channel whose reader is slow
//! never holds up the others.
//!
//! Each side has a session, a number of its own that a new start of it chooses anew. A side that
//! meets a new session of the other drops every channel: the guest restarted, or its agent did.
//! Until a side knows that the other has its session, it reads nothing but hellos, which leaves out
//! what the other wrote to an agent that has gone. Frames start with [`MAGIC`] and end with [`END`].
//! A frame that was cut off is made up by what comes after it, which doesn't end it with END: it
//! is dropped, and a side looks for MAGIC again from there. Each start of a side first writes
//! zeros enough to make up any frame, so that a frame that its last start cut off is dropped at
//! once, rather than once the new start's hellos have made it up.
//!
//! ```text
//! frame   MAGIC  kind: u8  0 0 0  channel: u32  length: u32  payload  END
//! hello   my session: u64, your session as I know it: u64 (0 if I don't),
//!         whether I know that you know mine: u8, which a side that doesn't is answered for
//! open    port: u32                            host → guest
//! accept  -                                    guest → host
//! refuse  why, UTF-8                           guest → host
//! data    bytes
//! credit  bytes that the other may send more of: u32
//! close   -                                    this direction is done
//! reset   -                                    the channel is gone, both ways
//! ```
//!
//! Numbers are little-endian.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::relay::Connection;

/// What every frame starts with.
pub const MAGIC: [u8; 4] = *b"SVMX";
/// What every frame ends with.
pub const END: [u8; 4] = *b"XMVS";
const HEADER: usize = 16;
/// The most that one frame carries.
pub const LARGEST_PAYLOAD: usize = 32 * 1024;
/// The longest frame: as many zeros make up the rest of any frame that was cut off.
const LONGEST_FRAME: usize = HEADER + LARGEST_PAYLOAD + END.len();
/// How many bytes of a channel may be on their way, in each direction, before the reader has
/// taken them.
pub const WINDOW: u32 = 256 * 1024;
/// How often a side that the other doesn't know yet says hello again.
const HELLO_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Kind {
    Hello = 1,
    Open = 2,
    Accept = 3,
    Refuse = 4,
    Data = 5,
    Credit = 6,
    Close = 7,
    Reset = 8,
}

impl Kind {
    fn of(byte: u8) -> Option<Self> {
        Some(match byte {
            1 => Self::Hello,
            2 => Self::Open,
            3 => Self::Accept,
            4 => Self::Refuse,
            5 => Self::Data,
            6 => Self::Credit,
            7 => Self::Close,
            8 => Self::Reset,
            _ => return None,
        })
    }
}

/// What the guest's side does with a channel that the host opens to `port`: the connection
/// whose other end serves it, or why there is none.
pub type Accept<C> = Box<dyn Fn(u32) -> io::Result<C> + Send + Sync>;

/// A frame, as it was read.
struct Frame {
    kind: Kind,
    channel: u32,
    payload: Vec<u8>,
}

fn encode(kind: Kind, channel: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(HEADER + payload.len() + END.len());
    frame.extend_from_slice(&MAGIC);
    frame.extend_from_slice(&[kind as u8, 0, 0, 0]);
    frame.extend_from_slice(&channel.to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&END);
    frame
}

/// Reads frames from a stream that may hold what isn't one: what is left of a frame that was cut
/// off, the frame itself, made up by what came after it, or bytes that were never meant for this
/// side. Those are skipped.
struct Frames<R> {
    reader: R,
    buffer: Vec<u8>,
}

impl<R: Read> Frames<R> {
    fn next(&mut self) -> io::Result<Option<Frame>> {
        loop {
            if let Some(frame) = self.parse() {
                return Ok(Some(frame));
            }
            let mut chunk = [0; 64 * 1024];
            match self.reader.read(&mut chunk) {
                Ok(0) => return Ok(None),
                Ok(count) => self.buffer.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn parse(&mut self) -> Option<Frame> {
        loop {
            // Up to where a frame may start.
            let start = self
                .buffer
                .windows(MAGIC.len())
                .position(|window| window == MAGIC)
                .unwrap_or_else(|| self.buffer.len().saturating_sub(MAGIC.len() - 1));
            self.buffer.drain(..start);
            if self.buffer.len() < HEADER {
                return None;
            }
            let kind = Kind::of(self.buffer[4]);
            let channel = u32::from_le_bytes(self.buffer[8..12].try_into().unwrap());
            let length = u32::from_le_bytes(self.buffer[12..16].try_into().unwrap()) as usize;
            let Some(kind) = kind.filter(|_| length <= LARGEST_PAYLOAD && self.buffer[5..8] == [0, 0, 0])
            else {
                // Not a frame after all: on to the next start.
                self.buffer.drain(..1);
                continue;
            };
            let end = HEADER + length;
            if self.buffer.len() < end + END.len() {
                return None;
            }
            if self.buffer[end..end + END.len()] != END {
                // Cut off, and made up by what came after it, which may hold frames.
                self.buffer.drain(..1);
                continue;
            }
            let payload = self.buffer[HEADER..end].to_vec();
            self.buffer.drain(..end + END.len());
            return Some(Frame {
                kind,
                channel,
                payload,
            });
        }
    }
}

/// What a channel's own threads are told, in order: bytes to write to its connection, or that the
/// other side has no more.
enum Delivery {
    Bytes(Vec<u8>),
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    /// The host has asked, and the guest hasn't answered.
    Opening,
    Open,
    Refused(String),
}

struct Channel<C> {
    phase: Phase,
    /// How much more this side may send.
    credit: u32,
    /// What the other side has sent that isn't written to the connection yet, which its credit
    /// keeps within [`WINDOW`]. A side that sends more is cut off.
    unread: u32,
    /// This side's end of the channel's connection, which the threads of the channel use.
    connection: C,
    deliveries: mpsc::Sender<Delivery>,
    /// Of the channel's two threads, those that haven't finished.
    running: u8,
}

struct State<C> {
    /// The other side's session, once it has said hello.
    peer: Option<u64>,
    /// The other side knows this side's session: frames other than hellos count.
    synced: bool,
    /// The other side doesn't know that this side knows it, and is to be told.
    owe_hello: bool,
    /// This side has said hello with the other's session since it met it. What it sends after
    /// that is read by the other.
    told: bool,
    /// The stream has ended: nothing more comes or goes.
    ended: bool,
    next_channel: u32,
    channels: HashMap<u32, Channel<C>>,
}

struct Inner<C> {
    session: u64,
    writer: Mutex<Box<dyn Write + Send>>,
    state: Mutex<State<C>>,
    changed: Condvar,
    accept: Option<Accept<C>>,
}

/// Connections, many at once, over one stream.
pub struct Mux<C: Connection> {
    inner: Arc<Inner<C>>,
}

impl<C: Connection> Clone for Mux<C> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

/// A number that a new start of a side has, and the last one probably didn't.
fn new_session() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos()),
    );
    hasher.write_u32(std::process::id());
    hasher.finish().max(1)
}

impl<C: Connection> Mux<C> {
    /// Runs channels over the stream that `reader` and `writer` are the two directions of. The
    /// guest's side has `accept`, which serves the channels that the host opens. The host's has
    /// none, and opens them with [`open`](Self::open).
    pub fn start(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        accept: Option<Accept<C>>,
    ) -> Self {
        let inner = Arc::new(Inner {
            session: new_session(),
            writer: Mutex::new(Box::new(writer)),
            state: Mutex::new(State {
                peer: None,
                synced: false,
                owe_hello: false,
                told: false,
                ended: false,
                next_channel: 1,
                channels: HashMap::new(),
            }),
            changed: Condvar::new(),
            accept,
        });
        {
            let inner = inner.clone();
            std::thread::spawn(move || {
                let mut frames = Frames {
                    reader,
                    buffer: Vec::new(),
                };
                while let Ok(Some(frame)) = frames.next() {
                    inner.receive(frame);
                }
                inner.end();
            });
        }
        {
            // Hellos, until the other side knows this one. Written from a thread of their own,
            // so that a stream that nobody reads holds up nothing else.
            let inner = inner.clone();
            std::thread::spawn(move || {
                // Zeros, which hold no MAGIC, before anything else: they make up a frame that the
                // last start of this side cut off, and that the other side would wait for the rest
                // of, with this start's hellos. It is dropped, as zeros don't end it with END.
                if inner.write(&vec![0; LONGEST_FRAME]).is_err() {
                    inner.end();
                    return;
                }
                let mut last = Instant::now() - HELLO_INTERVAL;
                loop {
                    let (said, peer) = {
                        let mut state = inner.state.lock().unwrap();
                        loop {
                            if state.ended {
                                return;
                            }
                            let untold = state.peer.is_some() && !state.told;
                            if state.owe_hello || untold || !state.synced && last.elapsed() >= HELLO_INTERVAL
                            {
                                state.owe_hello = false;
                                break (hello(inner.session, state.peer, state.synced), state.peer);
                            }
                            state = inner.changed.wait_timeout(state, HELLO_INTERVAL).unwrap().0;
                        }
                    };
                    last = Instant::now();
                    if inner.send(Kind::Hello, 0, &said).is_err() {
                        inner.end();
                        return;
                    }
                    let mut state = inner.state.lock().unwrap();
                    if peer.is_some() && state.peer == peer {
                        state.told = true;
                        inner.changed.notify_all();
                    }
                }
            });
        }
        Self { inner }
    }

    /// Whether the other side is there, and each side knows the other.
    pub fn connected(&self) -> bool {
        let state = self.inner.state.lock().unwrap();
        state.synced && state.told && !state.ended
    }

    /// Waits until the stream ends.
    pub fn wait_ended(&self) {
        let mut state = self.inner.state.lock().unwrap();
        while !state.ended {
            state = self.inner.changed.wait(state).unwrap();
        }
    }

    /// Opens a channel to `port` of the other side, which `connection` is this side's end of. It
    /// is waited for, for `limit` at most: that the other side is there, and says yes.
    pub fn open(&self, port: u32, connection: C, limit: Duration) -> io::Result<()> {
        let deadline = Instant::now() + limit;
        let inner = &self.inner;
        let channel = {
            let mut state = inner.state.lock().unwrap();
            // Once the other side has heard that this one knows it, it reads what comes next.
            while !(state.synced && state.told) && !state.ended {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "nothing answers on the other side",
                    ));
                }
                state = inner.changed.wait_timeout(state, left).unwrap().0;
            }
            if state.ended {
                return Err(ended());
            }
            let channel = state.next_channel;
            state.next_channel = state.next_channel.wrapping_add(1).max(1);
            let (deliveries, receiving) = mpsc::channel();
            state.channels.insert(
                channel,
                Channel {
                    phase: Phase::Opening,
                    credit: 0,
                    unread: 0,
                    connection: connection.duplicate()?,
                    deliveries,
                    running: 2,
                },
            );
            inner.spawn_delivery(channel, connection.duplicate()?, receiving);
            channel
        };
        if let Err(error) = inner.send(Kind::Open, channel, &port.to_le_bytes()) {
            inner.drop_channel(channel, false);
            return Err(error);
        }
        let mut state = inner.state.lock().unwrap();
        loop {
            match state.channels.get(&channel).map(|open| open.phase.clone()) {
                Some(Phase::Open) => break,
                Some(Phase::Refused(why)) => {
                    drop(state);
                    inner.drop_channel(channel, false);
                    return Err(io::Error::new(io::ErrorKind::ConnectionRefused, why));
                }
                Some(Phase::Opening) => {}
                // Dropped: the other side restarted, or the stream ended.
                None => return Err(ended()),
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                drop(state);
                inner.drop_channel(channel, true);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("nothing answers on port {port}"),
                ));
            }
            state = inner.changed.wait_timeout(state, left).unwrap().0;
        }
        drop(state);
        inner.spawn_pump(channel, connection);
        Ok(())
    }
}

fn ended() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "the other side has gone")
}

fn hello(mine: u64, theirs: Option<u64>, synced: bool) -> Vec<u8> {
    let mut payload = mine.to_le_bytes().to_vec();
    payload.extend_from_slice(&theirs.unwrap_or(0).to_le_bytes());
    payload.push(synced as u8);
    payload
}

impl<C: Connection> Inner<C> {
    fn send(&self, kind: Kind, channel: u32, payload: &[u8]) -> io::Result<()> {
        self.write(&encode(kind, channel, payload))
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let mut writer = self.writer.lock().unwrap();
        writer.write_all(bytes)?;
        writer.flush()
    }

    /// Ends every channel, as when the other side has restarted.
    fn drop_all(&self, state: &mut State<C>) {
        for (_, channel) in state.channels.drain() {
            channel.connection.shut(Shutdown::Both);
        }
    }

    fn end(&self) {
        let mut state = self.state.lock().unwrap();
        state.ended = true;
        self.drop_all(&mut state);
        self.changed.notify_all();
    }

    /// Forgets a channel and ends its connection, telling the other side if `tell`.
    fn drop_channel(&self, channel: u32, tell: bool) {
        let removed = self.state.lock().unwrap().channels.remove(&channel);
        if let Some(removed) = removed {
            removed.connection.shut(Shutdown::Both);
            self.changed.notify_all();
            if tell {
                _ = self.send(Kind::Reset, channel, &[]);
            }
        }
    }

    /// One of the channel's threads is done. The channel is forgotten once both are.
    fn finished(&self, channel: u32) {
        let mut state = self.state.lock().unwrap();
        if let Some(open) = state.channels.get_mut(&channel) {
            open.running -= 1;
            if open.running == 0 {
                state.channels.remove(&channel);
            }
        }
    }

    fn receive(self: &Arc<Self>, frame: Frame) {
        if frame.kind == Kind::Hello {
            return self.hello(&frame.payload);
        }
        let mut state = self.state.lock().unwrap();
        // From before the other side knew this one: meant for another start of it.
        if !state.synced {
            return;
        }
        match frame.kind {
            Kind::Hello => unreachable!("handled above"),
            Kind::Open => {
                drop(state);
                self.opened(frame);
            }
            Kind::Accept | Kind::Refuse => {
                if let Some(open) = state.channels.get_mut(&frame.channel)
                    && open.phase == Phase::Opening
                {
                    open.phase = if frame.kind == Kind::Accept {
                        open.credit = WINDOW;
                        Phase::Open
                    } else {
                        Phase::Refused(String::from_utf8_lossy(&frame.payload).into_owned())
                    };
                    self.changed.notify_all();
                }
            }
            Kind::Data => {
                if let Some(open) = state.channels.get_mut(&frame.channel) {
                    open.unread = open.unread.saturating_add(frame.payload.len() as u32);
                    if open.unread > WINDOW {
                        drop(state);
                        return self.drop_channel(frame.channel, true);
                    }
                    _ = open.deliveries.send(Delivery::Bytes(frame.payload));
                }
            }
            Kind::Close => {
                if let Some(open) = state.channels.get(&frame.channel) {
                    _ = open.deliveries.send(Delivery::End);
                }
            }
            Kind::Credit => {
                if let (Some(open), Ok(bytes)) = (
                    state.channels.get_mut(&frame.channel),
                    <[u8; 4]>::try_from(frame.payload.as_slice()),
                ) {
                    open.credit = open.credit.saturating_add(u32::from_le_bytes(bytes));
                    self.changed.notify_all();
                }
            }
            Kind::Reset => {
                if let Some(removed) = state.channels.remove(&frame.channel) {
                    removed.connection.shut(Shutdown::Both);
                    self.changed.notify_all();
                }
            }
        }
    }

    fn hello(&self, payload: &[u8]) {
        if payload.len() != 17 {
            return;
        }
        let theirs = u64::from_le_bytes(payload[..8].try_into().unwrap());
        let mine = u64::from_le_bytes(payload[8..16].try_into().unwrap());
        let they_are_synced = payload[16] != 0;
        let mut state = self.state.lock().unwrap();
        if state.peer != Some(theirs) {
            // A new start of the other side, whose channels went with the last one.
            self.drop_all(&mut state);
            state.peer = Some(theirs);
            state.told = false;
        }
        state.synced = mine == self.session;
        // The thread of hellos answers one that wants to hear that this side knows it.
        if !they_are_synced {
            state.owe_hello = true;
        }
        self.changed.notify_all();
    }

    /// The host opens a channel: the guest's side serves it, or says why not.
    fn opened(self: &Arc<Self>, frame: Frame) {
        let channel = frame.channel;
        let Some(accept) = &self.accept else {
            _ = self.send(
                Kind::Refuse,
                channel,
                b"this side opens channels, and serves none",
            );
            return;
        };
        let Ok(port) = <[u8; 4]>::try_from(frame.payload.as_slice()) else {
            return;
        };
        let accepted = accept(u32::from_le_bytes(port)).and_then(|connection| {
            let (deliver, pump) = (connection.duplicate()?, connection.duplicate()?);
            Ok((connection, deliver, pump))
        });
        let (connection, deliver, pump) = match accepted {
            Ok(ends) => ends,
            Err(error) => {
                _ = self.send(Kind::Refuse, channel, error.to_string().as_bytes());
                return;
            }
        };
        let (deliveries, receiving) = mpsc::channel();
        {
            let mut state = self.state.lock().unwrap();
            if let Some(old) = state.channels.insert(
                channel,
                Channel {
                    phase: Phase::Open,
                    credit: WINDOW,
                    unread: 0,
                    connection,
                    deliveries,
                    running: 2,
                },
            ) {
                old.connection.shut(Shutdown::Both);
            }
        }
        // Said before anything the channel carries.
        if self.send(Kind::Accept, channel, &[]).is_err() {
            self.drop_channel(channel, false);
            return;
        }
        self.spawn_delivery(channel, deliver, receiving);
        self.spawn_pump(channel, pump);
    }

    /// Writes what the other side sends to the channel's connection, and gives it credit for
    /// what has been written.
    fn spawn_delivery(
        self: &Arc<Self>,
        channel: u32,
        mut connection: C,
        deliveries: mpsc::Receiver<Delivery>,
    ) {
        let inner = self.clone();
        std::thread::spawn(move || {
            for delivery in deliveries {
                match delivery {
                    Delivery::Bytes(bytes) => {
                        if connection.write_all(&bytes).is_err() {
                            inner.drop_channel(channel, true);
                            break;
                        }
                        if let Some(open) = inner.state.lock().unwrap().channels.get_mut(&channel) {
                            open.unread = open.unread.saturating_sub(bytes.len() as u32);
                        }
                        let credit = (bytes.len() as u32).to_le_bytes();
                        // A write that failed may have left part of a frame: nothing after it
                        // would be read right.
                        if inner.send(Kind::Credit, channel, &credit).is_err() {
                            inner.end();
                            break;
                        }
                    }
                    Delivery::End => {
                        connection.shut(Shutdown::Write);
                        break;
                    }
                }
            }
            inner.finished(channel);
        });
    }

    /// Sends what the channel's connection has to say, as the other side has room for it, and
    /// says when it has no more.
    fn spawn_pump(self: &Arc<Self>, channel: u32, mut connection: C) {
        let inner = self.clone();
        std::thread::spawn(move || {
            let mut buffer = vec![0; LARGEST_PAYLOAD];
            loop {
                let count = match connection.read(&mut buffer) {
                    Ok(0) => {
                        let open = inner.state.lock().unwrap().channels.contains_key(&channel);
                        if open {
                            _ = inner.send(Kind::Close, channel, &[]);
                        }
                        break;
                    }
                    Ok(count) => count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        inner.drop_channel(channel, true);
                        break;
                    }
                };
                let mut sent = 0;
                while sent < count {
                    let room = {
                        let mut state = inner.state.lock().unwrap();
                        loop {
                            match state.channels.get_mut(&channel) {
                                None => break 0,
                                Some(open) if open.credit > 0 => {
                                    let room = (open.credit as usize).min(count - sent);
                                    open.credit -= room as u32;
                                    break room;
                                }
                                Some(_) => state = inner.changed.wait(state).unwrap(),
                            }
                        }
                    };
                    if room == 0 {
                        // The channel is gone.
                        connection.shut(Shutdown::Both);
                        inner.finished(channel);
                        return;
                    }
                    if inner
                        .send(Kind::Data, channel, &buffer[sent..sent + room])
                        .is_err()
                    {
                        inner.end();
                        return;
                    }
                    sent += room;
                }
            }
            inner.finished(channel);
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    /// A host's side and a guest's side, whose guest serves each port by echoing what it is sent,
    /// with the port in front, except port 0, which it refuses.
    fn pair() -> (Mux<UnixStream>, Mux<UnixStream>, UnixStream) {
        let (host, guest) = UnixStream::pair().unwrap();
        let accept: Accept<UnixStream> = Box::new(|port| {
            if port == 0 {
                return Err(io::Error::other("no such port"));
            }
            let (mine, theirs) = UnixStream::pair()?;
            std::thread::spawn(move || {
                let mut mine = mine;
                let mut writing = mine.try_clone().unwrap();
                writing.write_all(&port.to_le_bytes()).unwrap();
                io::copy(&mut mine, &mut writing).unwrap();
                writing.shutdown(Shutdown::Write).unwrap();
            });
            Ok(theirs)
        });
        let guest_mux = Mux::start(
            guest.try_clone().unwrap(),
            guest.try_clone().unwrap(),
            Some(accept),
        );
        let host_mux = Mux::start(host.try_clone().unwrap(), host.try_clone().unwrap(), None);
        (host_mux, guest_mux, host)
    }

    fn open(mux: &Mux<UnixStream>, port: u32) -> io::Result<UnixStream> {
        let (mine, theirs) = UnixStream::pair()?;
        mux.open(port, theirs, Duration::from_secs(5))?;
        Ok(mine)
    }

    #[test]
    fn channels_carry_bytes_both_ways_and_end_each_direction() {
        let (host, _guest, _transport) = pair();
        let mut stream = open(&host, 7).unwrap();
        stream.write_all(b"hello").unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        assert_eq!(answer, [&7u32.to_le_bytes()[..], b"hello"].concat());
    }

    #[test]
    fn many_channels_with_more_than_a_window_each_go_at_once() {
        let (host, _guest, _transport) = pair();
        let threads: Vec<_> = (1..=8u32)
            .map(|port| {
                let host = host.clone();
                std::thread::spawn(move || {
                    let mut stream = open(&host, port).unwrap();
                    let sent: Vec<u8> = (0..WINDOW as usize * 3)
                        .map(|i| (i % 251) as u8 ^ port as u8)
                        .collect();
                    let mut writing = stream.try_clone().unwrap();
                    let expected = sent.clone();
                    let writer = std::thread::spawn(move || {
                        writing.write_all(&sent).unwrap();
                        writing.shutdown(Shutdown::Write).unwrap();
                    });
                    let mut answer = Vec::new();
                    stream.read_to_end(&mut answer).unwrap();
                    writer.join().unwrap();
                    assert_eq!(&answer[..4], &port.to_le_bytes());
                    assert!(answer[4..] == expected[..], "port {port} came back changed");
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn a_refused_port_says_why() {
        let (host, _guest, _transport) = pair();
        let error = open(&host, 0).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
        assert!(error.to_string().contains("no such port"));
        // And the next one is served all the same.
        assert!(open(&host, 1).is_ok());
    }

    #[test]
    fn nothing_on_the_other_side_times_out() {
        let (host, _nobody) = UnixStream::pair().unwrap();
        let mux: Mux<UnixStream> = Mux::start(host.try_clone().unwrap(), host, None);
        let (_, theirs) = UnixStream::pair().unwrap();
        let error = mux.open(1, theirs, Duration::from_millis(300)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_side_that_sends_more_than_its_credit_is_cut_off() {
        let (host_end, mut guest_end) = UnixStream::pair().unwrap();
        let host: Mux<UnixStream> = Mux::start(host_end.try_clone().unwrap(), host_end, None);
        let mut frames = Frames {
            reader: guest_end.try_clone().unwrap(),
            buffer: Vec::new(),
        };
        let host_session = loop {
            let frame = frames.next().unwrap().unwrap();
            if frame.kind == Kind::Hello {
                break u64::from_le_bytes(frame.payload[..8].try_into().unwrap());
            }
        };
        guest_end
            .write_all(&encode(Kind::Hello, 0, &hello(5, Some(host_session), true)))
            .unwrap();
        let opened = {
            let host = host.clone();
            std::thread::spawn(move || {
                let (mine, theirs) = UnixStream::pair().unwrap();
                host.open(3, theirs, Duration::from_secs(5)).map(|()| mine)
            })
        };
        let channel = loop {
            let frame = frames.next().unwrap().unwrap();
            if frame.kind == Kind::Open {
                break frame.channel;
            }
        };
        guest_end.write_all(&encode(Kind::Accept, channel, &[])).unwrap();
        // Nobody reads the channel on the host. What its socket takes is credited back, but no more
        // than that, which differs between systems: the guest sends until it is cut off.
        let _stream = opened.join().unwrap().unwrap();
        std::thread::spawn(move || {
            let frame = encode(Kind::Data, channel, &vec![7; LARGEST_PAYLOAD]);
            for _ in 0..64 * WINDOW as usize / LARGEST_PAYLOAD {
                if guest_end.write_all(&frame).is_err() {
                    break;
                }
            }
        });
        loop {
            let frame = frames.next().unwrap().unwrap();
            if frame.kind == Kind::Reset {
                assert_eq!(frame.channel, channel);
                break;
            }
        }
    }

    #[test]
    fn frames_are_found_after_garbage_and_a_new_session_drops_channels() {
        let (host_end, mut guest_end) = UnixStream::pair().unwrap();
        let host: Mux<UnixStream> = Mux::start(host_end.try_clone().unwrap(), host_end, None);
        // A guest that the test plays, byte by byte.
        let mut frames = Frames {
            reader: guest_end.try_clone().unwrap(),
            buffer: Vec::new(),
        };
        let host_session = loop {
            let frame = frames.next().unwrap().unwrap();
            if frame.kind == Kind::Hello {
                break u64::from_le_bytes(frame.payload[..8].try_into().unwrap());
            }
        };
        // What an agent that has gone left, cut off, then the new agent's hello.
        guest_end
            .write_all(b"SVMX\x05\0\0\0\x01\0\0\0\xff\0\0\0half")
            .unwrap();
        guest_end.write_all(b"noise SVM").unwrap();
        // The first of them make up the frame that was cut off, which doesn't end with END: it
        // is dropped, and they are found again.
        for _ in 0..10 {
            guest_end
                .write_all(&encode(Kind::Hello, 0, &hello(11, Some(host_session), true)))
                .unwrap();
        }
        let opened = {
            let host = host.clone();
            std::thread::spawn(move || {
                let (mine, theirs) = UnixStream::pair().unwrap();
                host.open(9, theirs, Duration::from_secs(5)).map(|()| mine)
            })
        };
        let open = loop {
            let frame = frames.next().unwrap().unwrap();
            if frame.kind == Kind::Open {
                break frame;
            }
        };
        assert_eq!(open.payload, 9u32.to_le_bytes());
        guest_end
            .write_all(&encode(Kind::Accept, open.channel, &[]))
            .unwrap();
        guest_end
            .write_all(&encode(Kind::Data, open.channel, b"hi"))
            .unwrap();
        let mut stream = opened.join().unwrap().unwrap();
        let mut two = [0; 2];
        stream.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"hi");
        // The guest restarted: the channel ends.
        guest_end
            .write_all(&encode(Kind::Hello, 0, &hello(12, None, false)))
            .unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
        assert!(!host.connected() || host.inner.state.lock().unwrap().channels.is_empty());
    }

    #[test]
    fn a_new_start_is_met_at_once_after_the_last_cut_off_a_frame() {
        let (host_end, mut guest_end) = UnixStream::pair().unwrap();
        let host: Mux<UnixStream> = Mux::start(host_end.try_clone().unwrap(), host_end, None);
        // The agent that goes, which the test plays.
        let mut frames = Frames {
            reader: guest_end.try_clone().unwrap(),
            buffer: Vec::new(),
        };
        let host_session = loop {
            let frame = frames.next().unwrap().unwrap();
            if frame.kind == Kind::Hello {
                break u64::from_le_bytes(frame.payload[..8].try_into().unwrap());
            }
        };
        guest_end
            .write_all(&encode(Kind::Hello, 0, &hello(5, Some(host_session), true)))
            .unwrap();
        let opened = {
            let host = host.clone();
            std::thread::spawn(move || {
                let (mine, theirs) = UnixStream::pair().unwrap();
                host.open(3, theirs, Duration::from_secs(5)).map(|()| mine)
            })
        };
        let channel = loop {
            let frame = frames.next().unwrap().unwrap();
            if frame.kind == Kind::Open {
                break frame.channel;
            }
        };
        guest_end.write_all(&encode(Kind::Accept, channel, &[])).unwrap();
        let mut old = opened.join().unwrap().unwrap();
        old.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // It goes while it writes the most that a frame carries.
        let cut = encode(Kind::Data, channel, &[0; LARGEST_PAYLOAD]);
        guest_end.write_all(&cut[..HEADER + 4000]).unwrap();

        // The next start of the agent, whose hellos would otherwise make up the rest, for minutes.
        let accept: Accept<UnixStream> = Box::new(|port| {
            let (mine, theirs) = UnixStream::pair()?;
            std::thread::spawn(move || {
                let mut writing = mine.try_clone().unwrap();
                writing.write_all(&port.to_le_bytes()).unwrap();
            });
            Ok(theirs)
        });
        let guest = Mux::start(guest_end.try_clone().unwrap(), guest_end, Some(accept));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(host.connected() && host.inner.state.lock().unwrap().peer == Some(guest.inner.session)) {
            assert!(Instant::now() < deadline, "the host doesn't meet the new start");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut new = open(&host, 9).unwrap();
        let mut port = [0; 4];
        new.read_exact(&mut port).unwrap();
        assert_eq!(port, 9u32.to_le_bytes());
        // Nothing of the frame that was cut off, nor of the zeros that made it up, reached the
        // old agent's channel, which ended with it.
        let mut rest = Vec::new();
        old.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
    }
}
