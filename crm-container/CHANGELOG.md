# Changelog

All notable changes to `crm-container` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `CrmContainer::readable_frame_count`: the leading frames whose video sample, and
  timed-metadata sample wherever the timed-metadata index lists one, lie wholly inside
  the file. A recording cut short (copied while it was still being written, a full
  card, a partial transfer) keeps a `moov` that lists every frame recorded; a decoder
  that plays up to this count reaches its end instead of failing on the first missing
  frame. A timed-metadata index listing fewer samples than the video has frames is no
  cut and doesn't shorten the count.
- `CrmContainer::readable_audio_sample_count`: the same for the LPCM audio track, the
  leading samples wholly inside the file. O(chunks).

### Changed

- Every size the file states is checked against the file before anything is allocated
  for it: a box must end inside its parent, a video or timed-metadata sample table may
  not list more samples than the file has room for, and a sample is read only when it
  lies inside the file (an `Io` error of kind `UnexpectedEof` otherwise). Buffers sized
  from the file are reserved fallibly, so a size that is merely huge is an `Io` error
  of kind `OutOfMemory` instead of an abort.
- The LPCM audio track's sample table is held per chunk (where it starts, its first
  sample, how many, how long) instead of one 16-byte entry per sample-frame: a Canon
  clip's goes from 768 KB per recorded second (2.7 GB for an hour) to one entry per
  23 040 samples. What it takes comes from its `stco`/`co64` (and a per-sample `stsz`'s)
  bytes, so the file-length bound no longer applies to it: a long take whose copy
  stopped in its first seconds, which that bound used to leave silent, keeps its sound.
  `read_audio_samples_into` finds its first chunk by binary search and reads one span
  per chunk, or per run of chunks that adjoin in the file.
- The audio sample table is built on first use, so a reader that never touches the
  audio does not hold it.

## [0.2.1]

First release on crates.io.

- `CrmContainer`: parses `moov` only and reads video, timed-metadata and LPCM audio
  samples one at a time, never loading `mdat`.
- `Cmp1` CRX geometry, `ActiveCrop` from `CDI1`/`IAD1` (with a symmetric fallback),
  frame rate, `AudioFormat`, and the raw `CRAW` entry and Canon `uuid` box.
- `CrmContainerError` separates `Unsupported` (not a CRX movie) from `MissingBox` /
  `Parse` (damaged).

[Unreleased]: https://github.com/AdrianEddy/canon-raw/compare/crm-container-v0.2.1...HEAD
[0.2.1]: https://github.com/AdrianEddy/canon-raw/releases/tag/crm-container-v0.2.1
