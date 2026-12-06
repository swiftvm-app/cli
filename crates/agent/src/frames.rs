//! What a command that a job runs reads and writes, passed on as frames: the parts of running
//! a command for the host that are the same on every system.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use proto::agent::{Ended, Kind, LONGEST_FRAME, read_frame, write_frame};

use crate::Stream;

/// What a command left running in the background may hold its output open for good. Once the
/// command has ended, that output gets this long to come to its end.
pub const OUTPUT_GRACE: Duration = Duration::from_secs(2);
/// How often a running command's job looks up to see whether it is called off.
pub const LOOK_UP: Duration = Duration::from_millis(100);
/// How long the host gets to hang up once the job has ended.
const HANG_UP_GRACE: Duration = Duration::from_secs(5);

pub type Sender = Arc<Mutex<Option<Stream>>>;

/// Sends what `from` reads as frames of `kind`, until it ends or the job does.
pub fn pass_on(mut from: impl Read, kind: Kind, to: Sender, done: mpsc::Sender<()>) {
    let mut buffer = vec![0; LONGEST_FRAME];
    loop {
        let count = match from.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        let mut to = to.lock().unwrap();
        let Some(stream) = to.as_mut() else { break };
        if write_frame(stream, kind, &buffer[..count]).is_err() {
            *to = None;
            break;
        }
    }
    _ = done.send(());
}

/// Passes the host's input frames on to the command, and says on `hung_up` when the host hangs
/// up, which calls the job off.
pub fn feed(mut from: Stream, mut to: Option<impl Write>, hung_up: mpsc::Sender<()>) {
    loop {
        match read_frame(&mut from) {
            Ok(Some((Kind::Input, bytes))) if bytes.is_empty() => to = None,
            Ok(Some((Kind::Input, bytes))) => {
                // A command that has stopped reading takes no more.
                if let Some(input) = &mut to
                    && input.write_all(&bytes).is_err()
                {
                    to = None;
                }
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => {
                _ = hung_up.send(());
                return;
            }
        }
    }
}

/// Sends the frame that ends the job, and waits for the host to hang up: one that hangs up from
/// this end while input is still arriving could lose that frame.
pub fn finish(stream: &mut Stream, ended: &Ended, hung_up: &mpsc::Receiver<()>) {
    let end = serde_json::to_vec(ended).expect("plain data");
    if write_frame(stream, Kind::End, &end).is_ok() {
        _ = hung_up.recv_timeout(HANG_UP_GRACE);
    }
}
