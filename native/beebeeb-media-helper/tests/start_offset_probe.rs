//! The `System` route on Windows, in-process and unconfined: the helper's loop with a fake app on two in-memory
//! pipes, Windows' own decoders (Media Foundation) behind it, the media fixtures as the files
//! (`tests/fixtures/`, written by `scripts/media-fixtures.sh` at the checkpoint). A missing fixture is a failure.
//!
//! What the sandbox's system-decoder profile allows is the sandbox crate's tests; that the decode works inside it is
//! the VM rung's. The switch is given as on (`run_with_system(…, true)`, contract C6), so these tests keep their
//! meaning whatever the shipped switch `MEDIA_SYSTEM_DECODER_ON` is (on since 2026-11-20).
#![cfg(windows)]

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use beebeeb_media_helper::session::run_with_system;
use beebeeb_media_helper::sniff::{Bare, sniff};
use beebeeb_media_helper::{ROUTES, Route, route};
use beebeeb_media_protocol::{Codec, FromHelper, KindHint, ToHelper, read_to_app, write_msg};

struct ChanRead {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for ChanRead {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(next) => {
                    self.buf = next;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct ChanWrite(Sender<Vec<u8>>);

impl Write for ChanWrite {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.send(bytes.to_vec()).map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The app: answers `ReadAt` from the file, counts the reads past the end (there must be none).
struct App {
    to_helper: Sender<Vec<u8>>,
    from_helper: ChanRead,
    file: Vec<u8>,
    reads_past_end: usize,
    join: Option<JoinHandle<()>>,
}

impl App {
    fn start(file: Vec<u8>) -> App {
        let (to_helper, helper_in) = channel();
        let (helper_out, from_helper) = channel();
        let input = ChanRead {
            rx: helper_in,
            buf: Vec::new(),
            pos: 0,
        };
        let join = std::thread::spawn(move || run_with_system(input, ChanWrite(helper_out), ROUTES, true));
        App {
            to_helper,
            from_helper: ChanRead {
                rx: from_helper,
                buf: Vec::new(),
                pos: 0,
            },
            file,
            reads_past_end: 0,
            join: Some(join),
        }
    }

    fn send(&self, msg: &ToHelper) {
        let mut bytes = Vec::new();
        write_msg(&mut bytes, msg).expect("encodes");
        self.to_helper.send(bytes).expect("the helper is listening");
    }

    fn next(&mut self) -> FromHelper {
        loop {
            match read_to_app(&mut self.from_helper).expect("a message from the helper") {
                FromHelper::ReadAt { id, offset, len } => {
                    let end = offset + u64::from(len);
                    if end <= self.file.len() as u64 {
                        let bytes = self.file[offset as usize..end as usize].to_vec();
                        self.send(&ToHelper::Data { id, bytes });
                    } else {
                        self.reads_past_end += 1;
                        self.send(&ToHelper::DataFailed { id });
                    }
                }
                other => return other,
            }
        }
    }

    fn ask(&mut self, msg: ToHelper) -> FromHelper {
        self.send(&msg);
        self.next()
    }

    fn close(mut self) {
        self.send(&ToHelper::Close);
        if let Some(join) = self.join.take() {
            join.join().expect("the helper's loop ends on Close");
        }
    }
}

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|_| panic!("fixture {name} is missing: run scripts/media-fixtures.sh"))
}

/// Probe (dm-233 item 5): the first video frame's time on a clip whose video really starts late.
/// offset.mp4: an empty edit of 500 ms (media_time -1) then the clip: audio starts at 0, video at ~0.5 s.
/// plain.mp4: only the B-frame decoder-delay edit (media_time 80 ms): the first frame is at 0.
fn first_pts(name: &str) -> (Vec<u64>, bool) {
    let mut app = App::start(fixture(name));
    let opened = match app.ask(ToHelper::Open { len: app.file.len() as u64, hint: KindHint::Video }) {
        FromHelper::Opened(o) => o,
        other => panic!("open {name}: {other:?}"),
    };
    let has_audio = opened.audio.is_some();
    let mut times = Vec::new();
    for _ in 0..3 {
        match app.ask(ToHelper::WantVideo { w: 320, h: 180 }) {
            FromHelper::Frame { pts_ms, .. } => times.push(pts_ms),
            other => panic!("frame {name}: {other:?}"),
        }
    }
    app.close();
    (times, has_audio)
}

#[test]
fn probe_start_offset_of_video() {
    let (plain, pa) = first_pts("probe-plain.mp4");
    let (offset, oa) = first_pts("probe-offset.mp4");
    println!("PROBE plain  (decoder delay only) video pts_ms = {plain:?} audio={pa}");
    println!("PROBE offset (500 ms empty edit)  video pts_ms = {offset:?} audio={oa}");
    assert_eq!(plain[0], 0, "decoder delay must not show as a start offset");
    assert!(offset[0] >= 400, "a real 500 ms start offset must survive: first frame at {}", offset[0]);
}
