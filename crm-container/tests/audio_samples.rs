// SPDX-License-Identifier: MIT OR Apache-2.0

//! The LPCM audio track read through its sample tables: which bytes each sample
//! is, how many samples the tables place, how many the file holds, and how many
//! reads a run of them takes.
//!
//! Synthetic movies whose `mdat` byte at each file offset is that offset mod 251,
//! so every read is checked against the bytes the tables say it covers, worked
//! out here sample by sample from the boxes the test wrote. Each shape the tables
//! allow is covered: an identical-size `stsz` and one listing each sample's size,
//! `stsc` runs of different lengths, a run of empty chunks, chunks that adjoin in
//! the file and chunks with other bytes between them, and tables that list more
//! samples than chunks or more chunks than samples.

use std::io::{Cursor, ErrorKind, Read, Seek, SeekFrom};

use crm_container::{CrmContainer, CrmContainerError};

// ─────────────────────────────────────────────────────────────────────────────
// A minimal ISOBMFF builder (as in `hostile_sizes.rs`)
// ─────────────────────────────────────────────────────────────────────────────

fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + body.len());
    v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    v.extend_from_slice(typ);
    v.extend_from_slice(body);
    v
}

fn ftyp() -> Vec<u8> {
    let mut b = b"crx ".to_vec();
    b.extend_from_slice(&1u32.to_be_bytes());
    b.extend_from_slice(b"crx isom");
    bx(b"ftyp", &b)
}

fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
    let mut body = vec![0u8; 8];
    body.extend_from_slice(handler);
    body.extend_from_slice(&[0u8; 12]);
    bx(b"hdlr", &body)
}

fn mdhd(timescale: u32) -> Vec<u8> {
    let mut body = vec![0u8; 12];
    body.extend_from_slice(&timescale.to_be_bytes());
    body.extend_from_slice(&[0u8; 8]);
    bx(b"mdhd", &body)
}

fn stts(count: u32) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&count.to_be_bytes());
    body.extend_from_slice(&1u32.to_be_bytes());
    bx(b"stts", &body)
}

/// The sound track's sample sizes, as its `stsz` states them.
#[derive(Clone)]
enum Sizes {
    /// `count` samples of `size` bytes.
    Identical { size: u32, count: u32 },
    /// Each sample's size.
    Listed(Vec<u32>),
}

impl Sizes {
    fn stsz(&self) -> Vec<u8> {
        let mut body = vec![0u8; 4];
        match self {
            Sizes::Identical { size, count } => {
                body.extend_from_slice(&size.to_be_bytes());
                body.extend_from_slice(&count.to_be_bytes());
            }
            Sizes::Listed(sizes) => {
                body.extend_from_slice(&0u32.to_be_bytes());
                body.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
                for s in sizes {
                    body.extend_from_slice(&s.to_be_bytes());
                }
            }
        }
        bx(b"stsz", &body)
    }

    fn count(&self) -> u32 {
        match self {
            Sizes::Identical { count, .. } => *count,
            Sizes::Listed(sizes) => sizes.len() as u32,
        }
    }

    fn size(&self, i: u32) -> u32 {
        match self {
            Sizes::Identical { size, .. } => *size,
            Sizes::Listed(sizes) => sizes[i as usize],
        }
    }
}

/// `stsc` with `(first_chunk, samples_per_chunk)` runs.
fn stsc(runs: &[(u32, u32)]) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for &(first, per_chunk) in runs {
        body.extend_from_slice(&first.to_be_bytes());
        body.extend_from_slice(&per_chunk.to_be_bytes());
        body.extend_from_slice(&1u32.to_be_bytes());
    }
    bx(b"stsc", &body)
}

fn stco(offsets: &[u32]) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
    for o in offsets {
        body.extend_from_slice(&o.to_be_bytes());
    }
    bx(b"stco", &body)
}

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

/// A 16-bit mono `sowt` LPCM sample entry at 48 kHz, inside its `stsd`.
fn sowt_stsd() -> Vec<u8> {
    let mut entry = vec![0u8; 6];
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 8]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 4]);
    entry.extend_from_slice(&(48_000u32 << 16).to_be_bytes());
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&bx(b"sowt", &entry));
    bx(b"stsd", &body)
}

/// A sound track as its boxes state it: the sizes, the `stsc` runs, and where in
/// the `mdat` payload each chunk starts.
#[derive(Clone)]
struct Track {
    sizes: Sizes,
    runs: Vec<(u32, u32)>,
    /// Each chunk's offset from the start of the `mdat` payload.
    chunks: Vec<u32>,
}

impl Track {
    /// The samples each chunk holds, as a reader of the boxes places them: a
    /// chunk before the first run holds one, and chunks run out of samples at
    /// the `stsz` count.
    fn per_chunk(&self) -> Vec<u32> {
        let mut left = self.sizes.count();
        let mut spc = 1;
        (1..=self.chunks.len() as u32)
            .map(|chunk| {
                if let Some(&(_, n)) = self.runs.iter().rev().find(|&&(first, _)| first <= chunk) {
                    spc = n;
                }
                let n = spc.min(left);
                left -= n;
                n
            })
            .collect()
    }

    /// Every placed sample's `(file offset, size)`, worked out sample by sample.
    fn samples(&self, base: u32) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        for (&chunk, n) in self.chunks.iter().zip(self.per_chunk()) {
            let mut at = base + chunk;
            for _ in 0..n {
                let size = self.sizes.size(out.len() as u32);
                out.push((at, size));
                at += size;
            }
        }
        out
    }
}

/// `ftyp` + `moov` (a one-frame video track, then `track`) + an `mdat` of
/// `payload` bytes, of which the file holds the first `held`. Each payload byte
/// is its file offset mod 251. Returns the file and where the payload starts.
/// The one-byte frame shares the payload's first byte with the sound: nothing
/// here reads it.
fn movie(track: &Track, payload: u32, held: u32) -> (Vec<u8>, u32) {
    let head = |base: u32| {
        let video_stsz = Sizes::Identical { size: 1, count: 1 }.stsz();
        let vstbl =
            bx(b"stbl", &[bx(b"stsd", &craw_entry()), stts(1), video_stsz, stsc(&[(1, 1)]), stco(&[base])].concat());
        let vtrak = bx(b"trak", &bx(b"mdia", &[hdlr(b"vide"), mdhd(24_000), bx(b"minf", &vstbl)].concat()));
        let offsets: Vec<u32> = track.chunks.iter().map(|c| base + c).collect();
        let sstbl = bx(
            b"stbl",
            &[sowt_stsd(), stts(track.sizes.count()), track.sizes.stsz(), stsc(&track.runs), stco(&offsets)].concat(),
        );
        let strak = bx(b"trak", &bx(b"mdia", &[hdlr(b"soun"), mdhd(48_000), bx(b"minf", &sstbl)].concat()));
        [ftyp(), bx(b"moov", &[vtrak, strak].concat())].concat()
    };
    let base = head(0).len() as u32 + 8;
    let mut f = head(base);
    f.extend_from_slice(&(8 + payload).to_be_bytes());
    f.extend_from_slice(b"mdat");
    f.extend((base..base + held).map(|p| (p % 251) as u8));
    (f, base)
}

/// The bytes of samples `start..end`, sample by sample.
fn expected(samples: &[(u32, u32)], start: usize, end: usize) -> Vec<u8> {
    samples[start..end].iter().flat_map(|&(at, size)| (at..at + size).map(|p| (p % 251) as u8)).collect()
}

/// Every read of every run of samples, and of each sample alone, returns exactly
/// the bytes the tables place there.
fn reads_match_the_tables(track: &Track) {
    let payload = track.chunks.iter().max().unwrap() + 64;
    let (f, base) = movie(track, payload, payload);
    let samples = track.samples(base);
    let mut c = CrmContainer::load(Cursor::new(f)).expect("loads");
    assert_eq!(c.audio_sample_count(), samples.len(), "the samples the chunks place");
    assert_eq!(c.readable_audio_sample_count(), samples.len(), "an intact file holds them all");

    let mut buf = Vec::new();
    for start in 0..samples.len() {
        for end in start + 1..=samples.len() {
            let n = c.read_audio_samples_into(start, end - start, &mut buf).expect("a run inside the track");
            assert_eq!(n, buf.len());
            assert_eq!(buf, expected(&samples, start, end), "samples {start}..{end}");
        }
        c.read_audio_sample_into(start, &mut buf).expect("one sample");
        assert_eq!(buf, expected(&samples, start, start + 1), "sample {start}");
    }
}

/// A reader that counts the seeks to an absolute position: one per span read.
struct CountingSeeks {
    inner: Cursor<Vec<u8>>,
    absolute: usize,
}

impl Read for CountingSeeks {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for CountingSeeks {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        if matches!(to, SeekFrom::Start(_)) {
            self.absolute += 1;
        }
        self.inner.seek(to)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Which bytes each sample is
// ─────────────────────────────────────────────────────────────────────────────

/// Identical sizes, `stsc` runs of 5, then 0 (two empty chunks), then 3 samples a
/// chunk, and gaps of other bytes between chunks.
#[test]
fn identical_sizes_read_across_runs_and_empty_chunks() {
    reads_match_the_tables(&Track {
        sizes: Sizes::Identical { size: 3, count: 17 },
        runs: vec![(1, 5), (3, 0), (5, 3)],
        chunks: vec![0, 20, 40, 41, 50, 70, 90],
    });
}

/// A `stsz` listing each sample's size, over the same chunks.
#[test]
fn listed_sizes_read_across_runs_and_empty_chunks() {
    let sizes: Vec<u32> = (0..17).map(|i| [2, 4, 6][i % 3]).collect();
    reads_match_the_tables(&Track {
        sizes: Sizes::Listed(sizes),
        runs: vec![(1, 5), (3, 0), (5, 3)],
        chunks: vec![0, 40, 80, 81, 100, 130, 160],
    });
}

/// Chunks that adjoin in the file: a run across them is one span, read with one
/// seek; chunks with other bytes between them take one each.
#[test]
fn chunks_that_adjoin_read_in_one_go() {
    for (chunks, reads) in [(vec![0, 8, 16, 24], 1), (vec![0, 10, 20, 30], 4), (vec![0, 8, 20, 28], 2)] {
        let track = Track { sizes: Sizes::Identical { size: 2, count: 16 }, runs: vec![(1, 4)], chunks };
        let (f, base) = movie(&track, 64, 64);
        let samples = track.samples(base);
        let mut c = CrmContainer::load(CountingSeeks { inner: Cursor::new(f), absolute: 0 }).expect("loads");
        let mut buf = Vec::new();
        let before = c.get_ref().absolute;
        c.read_audio_samples_into(0, 16, &mut buf).expect("the whole track");
        assert_eq!(buf, expected(&samples, 0, 16));
        assert_eq!(c.get_ref().absolute - before, reads, "{:?}", track.chunks);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// How many samples the tables place, and the file holds
// ─────────────────────────────────────────────────────────────────────────────

/// A `stsz` listing more samples than the chunks hold: only the placed ones
/// count. A chunk table longer than the samples: its extra chunks hold none.
#[test]
fn the_count_is_what_the_chunks_place() {
    let short = Track { sizes: Sizes::Identical { size: 2, count: 100 }, runs: vec![(1, 4)], chunks: vec![0, 8, 16] };
    let (f, _) = movie(&short, 64, 64);
    assert_eq!(CrmContainer::load(Cursor::new(f)).unwrap().audio_sample_count(), 12);

    let long = Track { sizes: Sizes::Identical { size: 2, count: 6 }, runs: vec![(1, 4)], chunks: vec![0, 8, 16, 24] };
    reads_match_the_tables(&long);
    let (f, _) = movie(&long, 64, 64);
    assert_eq!(CrmContainer::load(Cursor::new(f)).unwrap().audio_sample_count(), 6);
}

/// Out of the track's range: the first sample past it is named; a zero-length
/// read clears the buffer.
#[test]
fn a_run_past_the_track_is_out_of_range() {
    let track = Track { sizes: Sizes::Identical { size: 2, count: 8 }, runs: vec![(1, 4)], chunks: vec![0, 8] };
    let (f, _) = movie(&track, 64, 64);
    let mut c = CrmContainer::load(Cursor::new(f)).unwrap();
    let mut buf = vec![1, 2, 3];
    assert_eq!(c.read_audio_samples_into(8, 0, &mut buf).unwrap(), 0);
    assert!(buf.is_empty());
    for (start, count, index) in [(7, 2, 8), (8, 1, 8), (0, 9, 8), (1, usize::MAX, u64::MAX)] {
        match c.read_audio_samples_into(start, count, &mut buf) {
            Err(CrmContainerError::FrameOutOfRange { index: i, count: 8 }) => assert_eq!(i, index),
            other => panic!("{start}+{count}: expected FrameOutOfRange, got {other:?}"),
        }
    }
    assert!(matches!(c.read_audio_sample_into(8, &mut buf), Err(CrmContainerError::FrameOutOfRange { .. })));
}

/// A file cut inside a chunk holds the chunks before it and that chunk's samples
/// that end before the cut, whichever form the sizes take; the first sample past
/// the cut is a short read.
#[test]
fn a_cut_inside_a_chunk_holds_the_samples_before_it() {
    let listed: Vec<u32> = (0..12).map(|i| [2, 6][i % 2]).collect();
    for sizes in [Sizes::Identical { size: 3, count: 12 }, Sizes::Listed(listed)] {
        let track = Track { sizes, runs: vec![(1, 4)], chunks: vec![0, 40, 80] };
        let (whole, base) = movie(&track, 120, 120);
        let samples = track.samples(base);
        // Inside the second chunk's third sample, one byte short of its end.
        let (at, size) = samples[6];
        let held = at + size - 1 - base;
        let (f, _) = movie(&track, 120, held);
        assert_eq!(f.len(), whole.len() - (120 - held) as usize);
        let mut c = CrmContainer::load(Cursor::new(f)).expect("an intact moov loads");
        assert_eq!(c.audio_sample_count(), 12, "the moov still describes every sample");
        assert_eq!(c.readable_audio_sample_count(), 6);
        let mut buf = Vec::new();
        c.read_audio_samples_into(0, 6, &mut buf).expect("the held samples read");
        assert_eq!(buf, expected(&samples, 0, 6));
        match c.read_audio_samples_into(6, 1, &mut buf).expect_err("sample 6 is cut") {
            CrmContainerError::Io(e) => assert_eq!(e.kind(), ErrorKind::UnexpectedEof, "{e}"),
            other => panic!("expected a short read, got {other:?}"),
        }
    }
}

/// A cut before a chunk that comes after a later one in the file still stops the
/// count there: the samples the file holds are the leading ones, in sample order.
#[test]
fn the_held_samples_are_the_leading_ones() {
    let track = Track { sizes: Sizes::Identical { size: 2, count: 12 }, runs: vec![(1, 4)], chunks: vec![0, 100, 8] };
    let (f, _) = movie(&track, 108, 50);
    let c = CrmContainer::load(Cursor::new(f)).expect("loads");
    assert_eq!(c.readable_audio_sample_count(), 4, "chunk 2 is past the cut, so chunk 3 doesn't count");
}
