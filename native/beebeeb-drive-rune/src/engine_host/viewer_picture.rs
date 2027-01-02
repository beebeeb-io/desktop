//! A picture's own limits, asked of its header BEFORE anything decodes it.
//!
//! A picture file of a few kilobytes can declare a canvas of hundreds of megabytes once decoded, and an animation
//! multiplies that by its frames. The toolkit's decoders have limits of their own, but they are the toolkit's
//! (larger, and not the same on every path). So the viewer reads what the file declares, from the same header
//! fields the decoder sizes its buffers from, and refuses before a decoder is started:
//! - a file that is not a PNG, a JPEG, a GIF or a WebP BY ITS CONTENT (whatever its name says) is not handed to
//!   a decoder at all: the toolkit picks a decoder by content, and only these four are the viewer's;
//! - a side over [`SIDE_MAX`], more pixels than [`PIXELS_MAX`], or (an animation) more decoded bytes over all
//!   frames than [`DECODED_BYTES_MAX`] is refused with the figures, for the view to say. A JPEG over the first two is
//!   still drawn from half its size, within limits of its own ([`only_at_half`]).
//!
//! The decode itself cannot be stopped part-way (the toolkit has no call for it). It is bounded by the limits
//! here; the worker asks whether it was cancelled before it starts one and drops the pixels after one that was.
//!
//! Must not: allocate from a declared size; read past the slice; log a byte.

/// The longest side decoded (the toolkit's own limit as well).
pub const SIDE_MAX: u32 = 8192;
/// The most pixels of one frame: a 48-megapixel photo fits; 200 MB as RGBA.
pub const PIXELS_MAX: u64 = 50_000_000;
/// The most decoded bytes over every frame of an animation (RGBA, 4 bytes a pixel).
pub const DECODED_BYTES_MAX: u64 = 256 * 1024 * 1024;

/// The longest side of a JPEG that is read at half its size.
pub const HALVED_SIDE_MAX: u32 = 16_384;
/// And its most pixels.
pub const HALVED_PIXELS_MAX: u64 = 120_000_000;

/// What a picture's header declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declared {
    pub width: u32,
    pub height: u32,
    /// 1 for a still.
    pub frames: u32,
}

/// A still photo wider or higher than this is drawn from half its size: what is left is still more than a window on a
/// 5K display has room for.
const HALVED_OVER: u32 = 7_680;
/// And of more pixels than this (a long panorama has too few to halve).
const HALVED_PIXELS: u64 = 30_000_000;

impl Declared {
    /// Whether it is drawn from half its size (a 48-megapixel photo is: a quarter of the memory, and no difference in
    /// the window).
    pub fn drawn_at_half(&self) -> bool {
        self.frames == 1
            && self.width.max(self.height) > HALVED_OVER
            && u64::from(self.width) * u64::from(self.height) > HALVED_PIXELS
    }
}

/// Whether a picture [`check`] says is too big may be drawn from half its size: a JPEG by its content, a still, and
/// within [`HALVED_SIDE_MAX`] and [`HALVED_PIXELS_MAX`] (the photos of 100 megapixels a phone makes).
pub fn only_at_half(bytes: &[u8], declared: Declared) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        && declared.frames == 1
        && declared.width.max(declared.height) <= HALVED_SIDE_MAX
        && u64::from(declared.width) * u64::from(declared.height) <= HALVED_PIXELS_MAX
}

/// Why a file is not decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not a PNG, JPEG, GIF or WebP by its content, or its header cannot be read.
    NotAPicture,
    /// It declares more than the viewer decodes.
    TooBig(Declared),
}

/// What `bytes` declares, held to the limits. `Ok`: it may be decoded.
pub fn check(bytes: &[u8]) -> Result<Declared, Refused> {
    let declared = declared(bytes).ok_or(Refused::NotAPicture)?;
    if declared.width == 0 || declared.height == 0 || declared.frames == 0 {
        return Err(Refused::NotAPicture);
    }
    let pixels = u64::from(declared.width) * u64::from(declared.height);
    let over = declared.width > SIDE_MAX
        || declared.height > SIDE_MAX
        || pixels > PIXELS_MAX
        || (declared.frames > 1
            && pixels.saturating_mul(4).saturating_mul(u64::from(declared.frames)) > DECODED_BYTES_MAX);
    if over {
        return Err(Refused::TooBig(declared));
    }
    Ok(declared)
}

/// What the header of `bytes` declares, by the file's own content. `None`: not one of the four, or cut short.
pub fn declared(bytes: &[u8]) -> Option<Declared> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(bytes)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        jpeg(bytes)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        gif(bytes)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        webp(bytes)
    } else {
        None
    }
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(
        bytes.get(at..at.checked_add(2)?)?.try_into().ok()?,
    )))
}

fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(
        bytes.get(at..at.checked_add(2)?)?.try_into().ok()?,
    )))
}

/// IHDR is the first chunk; an animation says how many frames in `acTL`, which comes before the first `IDAT`.
fn png(bytes: &[u8]) -> Option<Declared> {
    if bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    let (width, height) = (be32(bytes, 16)?, be32(bytes, 20)?);
    let mut frames = 1;
    let mut at = 8usize;
    // Chunks: length, type, data, CRC.
    while let (Some(length), Some(kind)) = (be32(bytes, at), bytes.get(at + 4..at + 8)) {
        match kind {
            b"IDAT" | b"IEND" => break,
            b"acTL" => frames = be32(bytes, at + 8)?.max(1),
            _ => {}
        }
        at = at.checked_add(12)?.checked_add(usize::try_from(length).ok()?)?;
    }
    Some(Declared { width, height, frames })
}

/// The first frame header (SOF) names the size; it comes before the first scan.
fn jpeg(bytes: &[u8]) -> Option<Declared> {
    let mut at = 2usize;
    loop {
        // A marker is 0xFF and a code; 0xFF bytes before it are fill.
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        let mut code = *bytes.get(at + 1)?;
        while code == 0xFF {
            at += 1;
            code = *bytes.get(at + 1)?;
        }
        at += 2;
        match code {
            // Markers that stand alone.
            0x01 | 0xD0..=0xD8 => continue,
            // The end, or a scan before any frame header.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let length = usize::try_from(be16(bytes, at)?).ok()?;
        if length < 2 {
            return None;
        }
        let is_frame_header = matches!(code, 0xC0..=0xCF) && !matches!(code, 0xC4 | 0xC8 | 0xCC);
        if is_frame_header {
            // Precision, then the height and the width.
            return Some(Declared {
                height: be16(bytes, at + 3)?,
                width: be16(bytes, at + 5)?,
                frames: 1,
            });
        }
        at = at.checked_add(length)?;
    }
}

/// The logical screen, and every image in the file: an image may be placed past the screen, so the canvas
/// counted is the larger of the two. A file cut short is what was read until then (its decoder will fail).
fn gif(bytes: &[u8]) -> Option<Declared> {
    let (mut width, mut height) = (le16(bytes, 6)?, le16(bytes, 8)?);
    let flags = *bytes.get(10)?;
    let table = |flags: u8| {
        if flags & 0x80 != 0 {
            3usize << ((flags & 7) + 1)
        } else {
            0
        }
    };
    let mut at = 13usize + table(flags);
    let mut frames = 0u32;
    // Sub-blocks: a length byte and that many bytes, ended by a zero length.
    let skip_blocks = |mut at: usize| -> Option<usize> {
        loop {
            let length = usize::from(*bytes.get(at)?);
            at += 1;
            if length == 0 {
                return Some(at);
            }
            at = at.checked_add(length)?;
        }
    };
    while let Some(&block) = bytes.get(at) {
        let next = match block {
            // An extension: its label, then sub-blocks.
            0x21 => skip_blocks(at + 2),
            // An image: where and how large, its own colour table, the code size, then sub-blocks.
            0x2C => (|| {
                let (left, top) = (le16(bytes, at + 1)?, le16(bytes, at + 3)?);
                let (w, h) = (le16(bytes, at + 5)?, le16(bytes, at + 7)?);
                width = width.max(left + w);
                height = height.max(top + h);
                frames = frames.saturating_add(1);
                skip_blocks(at + 10 + table(*bytes.get(at + 9)?) + 1)
            })(),
            _ => None,
        };
        match next {
            Some(next) => at = next,
            None => break,
        }
    }
    Some(Declared {
        width,
        height,
        frames: frames.max(1),
    })
}

/// The size a lossy bitstream states: a 3-byte frame tag, the start code, then 14 bits of width and of height.
/// `at`: where the chunk's data begins. `None`: not a key frame's header, or cut short.
fn vp8(bytes: &[u8], at: usize) -> Option<(u32, u32)> {
    if bytes.get(at + 3..at + 6)? != [0x9D, 0x01, 0x2A] {
        return None;
    }
    Some((le16(bytes, at + 6)? & 0x3FFF, le16(bytes, at + 8)? & 0x3FFF))
}

/// The size a lossless bitstream states: a signature byte, then 14 bits of width - 1 and 14 of height - 1.
fn vp8l(bytes: &[u8], at: usize) -> Option<(u32, u32)> {
    if *bytes.get(at)? != 0x2F {
        return None;
    }
    let packed = le32(bytes, at + 1)?;
    Some(((packed & 0x3FFF) + 1, ((packed >> 14) & 0x3FFF) + 1))
}

/// One top-level RIFF chunk: its name, where its data begins, and the length it states.
type Chunk = ([u8; 4], usize, usize);

/// The RIFF chunks of `bytes` from `from` on, one at a time and never collected: the walk stops where the
/// caller stops, so what it costs does not grow with the number of chunks. A chunk is a name, a length, and the
/// data padded to an even length. Each item is `Err` for a chunk that cannot be accounted for: its name or its
/// data does not lie inside the file, or the padding after it does not. The one exception: the pad byte of an
/// odd-length chunk may be missing when it would be the file's last byte; the chunk is then `Ok` and the walk
/// ends. The walk ends after an `Err`. Fewer than 8 bytes left at the end are not a chunk and end it quietly.
///
/// There is no cap on a metadata chunk (EXIF, XMP, ICCP): every chunk lies wholly inside the file, so a copy a
/// decoder makes of one is never larger than the file, and the viewer holds no file over `IN_MEMORY_MAX`. A cap
/// would refuse whole, valid photos (a large colour profile, a long editing history).
fn chunks(bytes: &[u8], from: usize) -> impl Iterator<Item = Result<Chunk, ()>> + '_ {
    let mut at = Some(from);
    std::iter::from_fn(move || {
        let start = at?;
        let (name, length) = (
            bytes.get(start..start.checked_add(4)?)?,
            le32(bytes, start.checked_add(4)?)?,
        );
        at = None;
        let found = (|| {
            let length = usize::try_from(length).ok()?;
            let data = start.checked_add(8)?;
            let end = data.checked_add(length)?;
            let next = end.checked_add(length & 1)?;
            // The data must lie inside the file. A pad byte past the end can only be the file's last byte (the
            // data ends exactly at the end then): the walk reaches `next`, finds nothing there and ends quietly.
            if end > bytes.len() {
                return None;
            }
            // `next` past the end (the missing pad) leaves `at` where the walk ends quietly.
            at = Some(next);
            Some(([name[0], name[1], name[2], name[3]], data, length))
        })();
        Some(found.ok_or(()))
    })
}

/// The two sizes one animation frame states: its own, and its bitstream's. `at`: where the frame's data begins;
/// `length`: the length the frame states. `None`: a frame this check cannot account for byte for byte.
///
/// The decoder does not look for a frame's bitstream by name. It reads the chunk after the frame's 16 bytes of
/// placement and timing: a lossy or a lossless bitstream is decoded as that, and after an alpha chunk WHATEVER
/// comes next is decoded as a lossy bitstream. It then steps to the next frame by this frame's length as stated,
/// not padded. So a frame is accounted for only when
/// - its length is even (the decoder's next frame is then where the chunk walk's next chunk is),
/// - it lies wholly inside the file,
/// - it holds exactly one bitstream chunk named lossy or lossless, or an alpha chunk and then one chunk named
///   lossy, each with its header inside its own chunk,
/// - and those chunks, then any further chunks the frame holds (each wholly inside it), padded, end exactly where
///   the frame ends: no byte is left over or missing.
fn frame(bytes: &[u8], at: usize, length: usize) -> Option<[(u32, u32); 2]> {
    if length & 1 == 1 {
        return None;
    }
    let end = at.checked_add(length).filter(|end| *end <= bytes.len())?;
    let three = |at: usize| Some(le32(bytes, at)? & 0x00FF_FFFF);
    let own = (three(at + 6)? + 1, three(at + 9)? + 1);
    // The chunk at `at` inside the frame: its name, its data (cut at the chunk's own end, so a header is never
    // read from what follows it), where the data begins, and where the next chunk begins.
    let inner = |at: usize| {
        let name = bytes.get(at..at.checked_add(4)?)?;
        let length = usize::try_from(le32(bytes, at + 4)?).ok()?;
        let data_end = at.checked_add(8)?.checked_add(length)?;
        let next = data_end.checked_add(length & 1)?;
        if next > end {
            return None;
        }
        Some((name, bytes.get(..data_end)?, at + 8, next))
    };
    let (name, within, data, next) = inner(at.checked_add(16)?)?;
    let (stated, next) = match name {
        b"VP8 " => (vp8(within, data)?, next),
        b"VP8L" => (vp8l(within, data)?, next),
        b"ALPH" => {
            let (name, within, data, next) = inner(next)?;
            if name != b"VP8 " {
                return None;
            }
            (vp8(within, data)?, next)
        }
        _ => return None,
    };
    // The WebP spec allows further chunks after the bitstream: each must lie wholly inside the frame, padded
    // correctly, and the last must end exactly where the frame ends (the decoder steps by the frame's length).
    let mut next = next;
    while next < end {
        next = inner(next)?.3;
    }
    (next == end).then_some([own, stated])
}

/// A plain file: the size in its one bitstream. An extended file (`VP8X`): the LARGEST of the canvas and of
/// every size stated inside it, because a decoder decodes each bitstream at the size that bitstream states and
/// compares it with the canvas only afterwards. Counted: the canvas, every lossy or lossless bitstream at the
/// top level, and for every animation frame (`ANMF`) its own size and its bitstream's ([`frame`]). A bitstream
/// whose header cannot be read, or a frame whose bytes are not all accounted for the way the decoder walks
/// them, makes the file not a picture: nothing whose size is unknown reaches a decoder.
fn webp(bytes: &[u8]) -> Option<Declared> {
    let data = 20usize;
    let still = |(width, height)| Declared {
        width,
        height,
        frames: 1,
    };
    match bytes.get(12..16)? {
        b"VP8X" => {
            let three = |at: usize| Some(le32(bytes, at)? & 0x00FF_FFFF);
            let (mut width, mut height) = (three(data + 4)? + 1, three(data + 7)? + 1);
            let mut frames = 0u32;
            let mut widen = |(w, h): (u32, u32)| {
                width = width.max(w);
                height = height.max(h);
            };
            // The decoder walks `ANMF` chunks differently from `frame()` when the header does not say animation.
            let animated = *bytes.get(data)? & 0x02 != 0;
            for found in chunks(bytes, 12) {
                let (name, at, length) = found.ok()?;
                // The data of this chunk and no more: a header is never read from what follows it.
                let within = bytes.get(..at + length)?;
                match &name {
                    b"VP8 " => widen(vp8(within, at)?),
                    b"VP8L" => widen(vp8l(within, at)?),
                    b"ANMF" => {
                        if !animated {
                            return None;
                        }
                        frames = frames.saturating_add(1);
                        frame(bytes, at, length)?.into_iter().for_each(&mut widen);
                    }
                    _ => {}
                }
            }
            Some(Declared {
                width,
                height,
                frames: frames.max(1),
            })
        }
        b"VP8 " | b"VP8L" => {
            let (name, at, length) = chunks(bytes, 12).next()?.ok()?;
            let within = bytes.get(..at + length)?;
            match &name {
                b"VP8 " => vp8(within, at),
                _ => vp8l(within, at),
            }
            .map(still)
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "viewer_picture_tests.rs"]
pub(crate) mod tests;
