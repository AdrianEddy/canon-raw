// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`CrmMovie::readable_frame_count`] on a recording cut short: the frames whose
//! two halves — the compressed video sample and the timed-metadata sample
//! `CrmGetImage` is handed with it — both lie inside the file.
//!
//! Synthetic movies laid out as Canon's cameras lay theirs: a run of video frames,
//! then that run's timed metadata. So a cut inside the run leaves video with no
//! metadata yet, which is not a whole frame. The builder is a near-twin of
//! `load_gates.rs`'s, with chunk offsets that point into a real `mdat`.
//!
//! Plus the shape `CrmMovie` declines and the container still counts: an intact
//! movie whose timed-metadata index lists fewer samples than it has frames, which
//! is no cut.

use std::io::Cursor;

use canon_raw::CrmError;
use canon_raw::crm_parser::CrmMovie;
use crm_container::{CANON_METADATA_BOX_UUID, CrmContainer};

/// `[u32 size][type][body]`.
fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + body.len());
    v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    v.extend_from_slice(typ);
    v.extend_from_slice(body);
    v
}

/// `hdlr` — only the handler type at body offset 8 is read.
fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
    let mut body = vec![0u8; 8];
    body.extend_from_slice(handler);
    body.extend_from_slice(&[0u8; 12]);
    bx(b"hdlr", &body)
}

/// `mdhd` v0 — timescale at body offset 12.
fn mdhd(timescale: u32) -> Vec<u8> {
    let mut body = vec![0u8; 12];
    body.extend_from_slice(&timescale.to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&[0u8; 4]);
    bx(b"mdhd", &body)
}

/// `stts` with one run of `count` samples at `delta` ticks.
fn stts(count: u32, delta: u32) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&count.to_be_bytes());
    body.extend_from_slice(&delta.to_be_bytes());
    bx(b"stts", &body)
}

/// `stsz` with a constant `size` for `count` samples.
fn stsz(size: u32, count: u32) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&size.to_be_bytes());
    body.extend_from_slice(&count.to_be_bytes());
    bx(b"stsz", &body)
}

/// `stsc` — one entry: chunk 1 onwards holds `per_chunk` samples.
fn stsc(per_chunk: u32) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&per_chunk.to_be_bytes());
    body.extend_from_slice(&1u32.to_be_bytes());
    bx(b"stsc", &body)
}

/// `stco` with a single chunk at `offset`.
fn stco(offset: u32) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&offset.to_be_bytes());
    bx(b"stco", &body)
}

/// A `CRAW` VisualSampleEntry carrying the `CMP1` geometry box.
fn craw_entry() -> Vec<u8> {
    let mut body = vec![0u8; 0x18];
    body.extend_from_slice(&64u16.to_be_bytes());
    body.extend_from_slice(&32u16.to_be_bytes());
    body.extend_from_slice(&[0u8; 0x2E]);
    let mut cmp1 = vec![0u8; 48];
    cmp1[4..6].copy_from_slice(&0x100u16.to_be_bytes());
    cmp1[8..12].copy_from_slice(&64u32.to_be_bytes());
    cmp1[12..16].copy_from_slice(&32u32.to_be_bytes());
    cmp1[16..20].copy_from_slice(&64u32.to_be_bytes());
    cmp1[20..24].copy_from_slice(&32u32.to_be_bytes());
    cmp1[24] = 12;
    cmp1[25] = 0x40;
    body.extend_from_slice(&bx(b"CMP1", &cmp1));
    bx(b"CRAW", &body)
}

/// The Canon `uuid` metadata box the SDK path requires.
fn canon_uuid_box() -> Vec<u8> {
    let mut body = CANON_METADATA_BOX_UUID.to_vec();
    body.extend_from_slice(&bx(b"CNCV", b"synthetic"));
    bx(b"uuid", &body)
}

/// One `trak` with `handler` and `samples` samples of `size` bytes, all in one
/// chunk at `chunk`.
fn trak(handler: &[u8; 4], sample_entry: Vec<u8>, samples: u32, size: u32, chunk: u32) -> Vec<u8> {
    let stbl = bx(
        b"stbl",
        &[bx(b"stsd", &sample_entry), stsz(size, samples), stts(samples, 1001), stsc(samples), stco(chunk)].concat(),
    );
    bx(b"trak", &bx(b"mdia", &[hdlr(handler), mdhd(24_000), bx(b"minf", &stbl)].concat()))
}

const FRAMES: u32 = 4;
const VIDEO_SIZE: u32 = 16;
const META_SIZE: u32 = 8;

/// The whole movie — `FRAMES` video samples, then their timed metadata — and
/// where its `mdat` payload starts.
fn movie() -> (Vec<u8>, u32) {
    movie_with_meta(FRAMES)
}

/// The whole movie with a timed-metadata index of `meta` samples: `FRAMES` video
/// samples, then those `meta` metadata samples, every one inside the file.
fn movie_with_meta(meta: u32) -> (Vec<u8>, u32) {
    let payload = FRAMES * VIDEO_SIZE + meta * META_SIZE;
    let build = |video: u32, meta_chunk: u32| {
        let moov = bx(
            b"moov",
            &[
                trak(b"vide", craw_entry(), FRAMES, VIDEO_SIZE, video),
                trak(b"meta", Vec::new(), meta, META_SIZE, meta_chunk),
                canon_uuid_box(),
            ]
            .concat(),
        );
        let ftyp = {
            let mut b = b"crx ".to_vec();
            b.extend_from_slice(&1u32.to_be_bytes());
            b.extend_from_slice(b"crx isom");
            bx(b"ftyp", &b)
        };
        [ftyp, moov, bx(b"mdat", &vec![0xAAu8; payload as usize])].concat()
    };
    let base = build(0, 0).len() as u32 - payload;
    (build(base, base + FRAMES * VIDEO_SIZE), base)
}

/// The movie cut to its first `len` bytes past the `mdat` payload's start.
fn cut_at(len: u32) -> CrmMovie<Cursor<Vec<u8>>> {
    let (mut f, base) = movie();
    f.truncate((base + len) as usize);
    CrmMovie::load(Cursor::new(f)).expect("a movie cut after its moov loads")
}

#[test]
fn an_intact_movie_holds_every_frame() {
    let movie = CrmMovie::load(Cursor::new(movie().0)).expect("loads");
    assert_eq!(movie.frame_count(), u64::from(FRAMES));
    assert_eq!(movie.readable_frame_count(), u64::from(FRAMES));
}

/// The file ends inside frame 2's timed metadata: frames 0 and 1 are whole, and
/// the index still lists all four.
#[test]
fn a_cut_inside_a_frame_keeps_the_frames_before_it() {
    let mut movie = cut_at(FRAMES * VIDEO_SIZE + 2 * META_SIZE + META_SIZE / 2);
    assert_eq!(movie.frame_count(), u64::from(FRAMES), "the index lists every frame recorded");
    assert_eq!(movie.readable_frame_count(), 2);
    movie.read_compressed_frame(1).expect("frame 1's video reads");
    movie.read_timed_meta(1).expect("and its metadata");
    movie.read_timed_meta(2).expect_err("frame 2's metadata is cut");
}

/// The file ends exactly where frame 2's metadata ends: three whole frames.
#[test]
fn a_cut_at_a_frame_boundary_keeps_that_frame() {
    let mut movie = cut_at(FRAMES * VIDEO_SIZE + 3 * META_SIZE);
    assert_eq!(movie.readable_frame_count(), 3);
    movie.read_timed_meta(2).expect("frame 2's metadata reads");
}

/// Every video sample is in the file and none of their metadata: a video sample
/// alone is not a frame `CrmGetImage` can develop, so none is whole.
#[test]
fn video_without_its_metadata_is_not_a_whole_frame() {
    let mut movie = cut_at(FRAMES * VIDEO_SIZE);
    assert_eq!(movie.readable_frame_count(), 0);
    movie.read_compressed_frame(u64::from(FRAMES) - 1).expect("the video is all there");
}

/// Cut inside the first video sample: nothing at all is whole.
#[test]
fn a_cut_before_the_first_frame_holds_none() {
    assert_eq!(cut_at(VIDEO_SIZE / 2).readable_frame_count(), 0);
}

/// An intact movie whose timed-metadata index lists fewer samples than it has
/// frames — one fewer, or just one — is not cut short: no metadata sample it
/// lists is missing from the file, so the container counts every frame. The SDK
/// path, which hands `CrmGetImage` a metadata sample per frame, declines it
/// (`MissingData`), and a decoder without that need plays every frame.
#[test]
fn a_metadata_index_shorter_than_the_video_is_no_cut() {
    for meta in [FRAMES - 1, 1] {
        let (f, _) = movie_with_meta(meta);
        let c = CrmContainer::load(Cursor::new(f.clone())).expect("the container loads");
        assert_eq!(c.timed_meta_count(), u64::from(meta));
        assert_eq!(c.readable_frame_count(), c.frame_count(), "{meta} metadata samples for {FRAMES} frames");
        match CrmMovie::load(Cursor::new(f)) {
            Err(CrmError::MissingData(_)) => {}
            other => panic!("the SDK path declines {meta} metadata samples for {FRAMES} frames, got {other:?}"),
        }
    }
}

/// The same movie cut short still stops at the first frame whose LISTED metadata
/// runs past the end: here inside frame 1's.
#[test]
fn a_listed_metadata_sample_past_the_end_still_cuts() {
    let (mut f, base) = movie_with_meta(FRAMES - 1);
    f.truncate((base + FRAMES * VIDEO_SIZE + META_SIZE + META_SIZE / 2) as usize);
    let c = CrmContainer::load(Cursor::new(f)).expect("a movie cut after its moov loads");
    assert_eq!(c.frame_count(), u64::from(FRAMES));
    assert_eq!(c.readable_frame_count(), 1);
}
