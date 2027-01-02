//! The start offset of an MP4/MOV video track: the empty edits (`media_time` -1) at the head of its edit list.
//!
//! Media Foundation hides them. Measured on Windows 11 (dm-236, a clip made with `ffmpeg -itsoffset 0.5`): its first
//! video sample is at 0 ms with a 500 ms empty edit and at 80 ms with only a B-frame decoder-delay edit, so the real
//! offset is gone from the times it gives. `find_origin` takes the first sample's time off (the decoder delay); the
//! real offset read here is put back, so the video keeps its place against the audio clock, which starts at 0.
//!
//! Pure and bounded: it reads the top-level boxes up to `moov`, and `moov` itself only if it is at most
//! `MAX_MOOV`. Anything it does not understand is "no offset" (0), never an error: the plain clip plays as before.

use std::io;

/// A `moov` bigger than this is not read (a hostile or exotic file plays without the offset).
const MAX_MOOV: u64 = 16 * 1024 * 1024;

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

/// The children of a box body: (type, body).
fn children(body: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= body.len() {
        let Some(size) = be32(body, at) else { break };
        let kind: [u8; 4] = body[at + 4..at + 8].try_into().unwrap_or([0; 4]);
        let (head, size) = match size {
            0 => (8, body.len() - at),
            1 => match be64(body, at + 8) {
                Some(s) => (16, usize::try_from(s).unwrap_or(usize::MAX)),
                None => break,
            },
            s => (8, s as usize),
        };
        if size < head || at.checked_add(size).is_none_or(|end| end > body.len()) {
            break;
        }
        out.push((kind, &body[at + head..at + size]));
        at += size;
    }
    out
}

fn child<'a>(body: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(body).into_iter().find(|c| &c.0 == kind).map(|c| c.1)
}

/// The leading empty edits of the first video track in `moov`'s body, in ms.
fn offset_in_moov(moov: &[u8]) -> Option<u64> {
    let mvhd = child(moov, b"mvhd")?;
    let movie_scale = if *mvhd.first()? == 1 {
        be32(mvhd, 20)?
    } else {
        be32(mvhd, 12)?
    };
    if movie_scale == 0 {
        return None;
    }
    for (kind, trak) in children(moov) {
        if &kind != b"trak" {
            continue;
        }
        let Some(hdlr) = child(child(trak, b"mdia")?, b"hdlr") else {
            continue;
        };
        if hdlr.get(8..12) != Some(b"vide") {
            continue;
        }
        // The first video track is the one Media Foundation plays.
        let elst = child(child(trak, b"edts")?, b"elst")?;
        let version = *elst.first()?;
        let count = be32(elst, 4)? as usize;
        let mut at = 8usize;
        let mut total: u128 = 0;
        for _ in 0..count {
            let (duration, media_time, step) = if version == 1 {
                (be64(elst, at)?, be64(elst, at + 8)? as i64, 20)
            } else {
                (u64::from(be32(elst, at)?), i64::from(be32(elst, at + 4)? as i32), 12)
            };
            if media_time != -1 {
                break;
            }
            total += u128::from(duration);
            at += step;
        }
        return u64::try_from(total * 1000 / u128::from(movie_scale)).ok();
    }
    None
}

/// The first video track's real start offset in ms (0 when there is none or the file is not an MP4/MOV).
/// `read_at(offset, buf)` fills `buf` from the file; `len` is the file's length.
pub fn video_start_offset_ms(len: u64, read_at: impl Fn(u64, &mut [u8]) -> io::Result<()>) -> u64 {
    let mut at = 0u64;
    // A file has a handful of top-level boxes; the bound keeps a hostile one from making many reads.
    for _ in 0..64 {
        if at.checked_add(8).is_none_or(|end| end > len) {
            return 0;
        }
        let mut head = [0u8; 16];
        let have = (len - at).min(16) as usize;
        if read_at(at, &mut head[..have]).is_err() {
            return 0;
        }
        let Some(size32) = be32(&head, 0) else { return 0 };
        let (hlen, size) = match size32 {
            0 => (8, len - at),
            1 => match (have == 16, be64(&head, 8)) {
                (true, Some(s)) => (16, s),
                _ => return 0,
            },
            s => (8, u64::from(s)),
        };
        if size < hlen {
            return 0;
        }
        if &head[4..8] == b"moov" {
            let body = size.min(len - at) - hlen;
            if body > MAX_MOOV {
                return 0;
            }
            let mut moov = vec![0u8; body as usize];
            if read_at(at + hlen, &mut moov).is_err() {
                return 0;
            }
            return offset_in_moov(&moov).unwrap_or(0);
        }
        at = match at.checked_add(size) {
            Some(next) => next,
            None => return 0,
        };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn file(edits: &[(u32, i32)], handler: &[u8; 4]) -> Vec<u8> {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let mut hdlr = vec![0u8; 12];
        hdlr[8..12].copy_from_slice(handler);
        let mut elst = vec![0, 0, 0, 0];
        elst.extend_from_slice(&(edits.len() as u32).to_be_bytes());
        for (d, m) in edits {
            elst.extend_from_slice(&d.to_be_bytes());
            elst.extend_from_slice(&m.to_be_bytes());
            elst.extend_from_slice(&[0, 1, 0, 0]);
        }
        let trak = bx(
            b"trak",
            &[bx(b"edts", &bx(b"elst", &elst)), bx(b"mdia", &bx(b"hdlr", &hdlr))].concat(),
        );
        let mut f = bx(b"ftyp", b"isom\0\0\0\0");
        f.extend(bx(b"mdat", &[1, 2, 3]));
        f.extend(bx(b"moov", &[bx(b"mvhd", &mvhd), trak].concat()));
        f
    }

    fn offset(f: &[u8]) -> u64 {
        video_start_offset_ms(f.len() as u64, |at, buf| {
            let at = at as usize;
            buf.copy_from_slice(f.get(at..at + buf.len()).ok_or(io::ErrorKind::UnexpectedEof)?);
            Ok(())
        })
    }

    #[test]
    fn empty_edit_is_the_offset_decoder_delay_is_not() {
        assert_eq!(offset(&file(&[(500, -1), (2000, 80)], b"vide")), 500);
        assert_eq!(offset(&file(&[(2000, 80)], b"vide")), 0);
        assert_eq!(offset(&file(&[(500, -1), (2000, 80)], b"soun")), 0);
        assert_eq!(offset(b"not an mp4 at all, but long enough"), 0);
    }
}
