//! The smallest Matroska stream that carries raw BGRA pictures with their own times: ffmpeg reads it from a pipe. Raw
//! video has no time stamps, so a source that sends only what changed needs a container (`V_UNCOMPRESSED`, 1 ms ticks).
use super::pacer::Frame;
use std::io::Write;

/// An element: id, an 8-byte size, the data.
fn element(id: &[u8], data: &[u8]) -> Vec<u8> {
    let mut v = id.to_vec();
    v.extend(size(data.len() as u64));
    v.extend_from_slice(data);
    v
}

fn size(n: u64) -> [u8; 8] {
    (n | 1 << 56).to_be_bytes()
}

fn uint(id: &[u8], v: u64) -> Vec<u8> {
    element(id, &v.to_be_bytes())
}

/// Everything before the first picture, for `w`x`h` BGRA; the segment has no end ("unknown size"). `fps` sets how long
/// the last picture lasts (else ffmpeg takes it from the gap before).
pub fn header(w: u32, h: u32, fps: u32) -> Vec<u8> {
    let ebml = [
        uint(&[0x42, 0x86], 1),
        uint(&[0x42, 0xF7], 1),
        uint(&[0x42, 0xF2], 4),
        uint(&[0x42, 0xF3], 8),
        element(&[0x42, 0x82], b"matroska"),
        uint(&[0x42, 0x87], 4),
        uint(&[0x42, 0x85], 2),
    ]
    .concat();
    let info = uint(&[0x2A, 0xD7, 0xB1], 1_000_000);
    let video = [uint(&[0xB0], w.into()), uint(&[0xBA], h.into()), element(&[0x2E, 0xB5, 0x24], b"BGRA")].concat();
    let track = [uint(&[0xD7], 1), uint(&[0x73, 0xC5], 1), uint(&[0x83], 1), element(&[0x86], b"V_UNCOMPRESSED"), uint(&[0x23, 0xE3, 0x83], 1_000_000_000 / u64::from(fps.max(1))), element(&[0xE0], &video)].concat();
    let mut v = element(&[0x1A, 0x45, 0xDF, 0xA3], &ebml);
    v.extend([0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    v.extend(element(&[0x15, 0x49, 0xA9, 0x66], &info));
    v.extend(element(&[0x16, 0x54, 0xAE, 0x6B], &element(&[0xAE], &track)));
    v
}

/// One picture shown from `ms` on, as its own cluster (rows tightly packed).
pub fn write_frame(out: &mut impl Write, f: &Frame, ms: u64) -> std::io::Result<()> {
    let picture = f.w as usize * 4 * f.h as usize;
    let mut head = uint(&[0xE7], ms);
    head.push(0xA3); // SimpleBlock: track 1, relative time 0, key frame
    head.extend(size(picture as u64 + 4));
    head.extend([0x81, 0, 0, 0x80]);
    let mut cluster = vec![0x1F, 0x43, 0xB6, 0x75];
    cluster.extend(size((head.len() + picture) as u64));
    cluster.extend(head);
    out.write_all(&cluster)?;
    f.write_tight(out)
}

/// The pictures of a stream written by `header` + `write_frame`: (time in ms, bytes).
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn frames(mut b: &[u8]) -> Vec<(u64, Vec<u8>)> {
    let mut out = Vec::new();
    while let Some(i) = b.windows(4).position(|w| w == [0x1F, 0x43, 0xB6, 0x75]) {
        let len = |at: &[u8]| (u64::from_be_bytes(at[..8].try_into().unwrap()) & !(0xFF << 56)) as usize;
        let n = len(&b[i + 4..]);
        let body = &b[i + 12..i + 12 + n];
        // Timestamp (1 + 8 + 8), then SimpleBlock id, size, 4 header bytes
        let ms = u64::from_be_bytes(body[9..17].try_into().unwrap());
        out.push((ms, body[17 + 1 + 8 + 4..].to_vec()));
        b = &b[i + 12 + n..];
    }
    out
}
