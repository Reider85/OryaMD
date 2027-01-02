//! Constant-memory document profile gathered by a streaming first pass.
//!
//! [`DocProfile`] is a compact summary of document-wide statistics used by the
//! heuristic cascade (ADR-0004, ARCHITECT §4.1). It never stores document text
//! or fragments of it: every field is a fixed-size array, an enum, or a `Vec`
//! capped at [`MAX_X_CLUSTERS`]. The total size is bounded by
//! [`PROFILE_MAX_SIZE_BYTES`] regardless of input size.
//!
//! Two collection modes are supported:
//!
//! * **First pass / mmap** — [`DocProfile::scan`] reads a seekable
//!   [`ByteSource`] in bounded chunks and restores its position so the decoder
//!   sees the whole input afterwards. Nothing but a 64 KiB chunk buffer is
//!   held, so mmap pages are never collected into a heap buffer.
//! * **Online / pipe** — a non-seekable [`ByteSource::Reader`] cannot be read
//!   twice. There [`DocProfile::scan`] only inspects the replayable head sample
//!   (≤ [`ENCODING_SAMPLE_MAX_BYTES`]) and marks the result
//!   [`complete = false`](DocProfile::complete); [`DocProfileBuilder`] can then
//!   be fed by the same bytes during decoding to refine the profile online
//!   without buffering the document.
//!
//! Order of traversal is fixed and no hash collections are used, so the same
//! input always yields the same profile.

use std::io::Read;

use crate::encoding::{resolve_profile_encoding, Encoding, ENCODING_SAMPLE_MAX_BYTES};
use crate::{ByteSource, DecodeCfg, DecodeError, FileFormat, IoError};

/// Version of the profile layout; bumped when fields or bucket semantics change.
///
/// Persisted profiles (prompt 3.10) must reject mismatched versions.
pub const PROFILE_VERSION: u32 = 1;

/// Number of tracked delimiter kinds: `|`, `\t`, `;`.
pub const DELIMITER_COUNT: usize = 3;
/// Number of buckets for per-delimiter column counts (last bucket = `15+`).
pub const MAX_DELIMITER_BUCKETS: usize = 16;
/// Number of indent-depth and indent-step buckets (last bucket = `31+`).
pub const MAX_INDENT_DEPTH: usize = 32;
/// Number of line-width buckets (0, 1..8, …, 105..112, `113+`).
pub const MAX_WIDTH_BUCKETS: usize = 16;
/// Number of quantized font-size buckets (4 pt per bucket, last bucket = `124+ pt`).
pub const MAX_FONT_BUCKETS: usize = 32;
/// Hard cap on X-coordinate clusters stored in a profile.
pub const MAX_X_CLUSTERS: usize = 32;
/// Maximum number of bytes of a single line analyzed for rhythm/markers.
///
/// Longer lines still contribute their full length to [`WidthProfile`], but
/// only this prefix is scanned for delimiters, indentation and markers.
pub const PROFILE_LINE_CAP_BYTES: usize = 4096;
/// Upper bound on `size_of::<DocProfile>()`; asserted by the contract test.
pub const PROFILE_MAX_SIZE_BYTES: usize = 4096;
/// Number of marker kinds recognized at line start.
pub const MARKER_COUNT: usize = 11;

/// Fixed X-coordinate tolerance used by the O(1) online cluster accumulator.
///
/// The tier-2 cascade may override this with a median-gap-derived tolerance.
pub const CLUSTER_TOLERANCE: u32 = 8;

const SCAN_CHUNK_BYTES: usize = 64 * 1024;
const INDENT_TAB_COLUMNS: u32 = 4;

/// Tracked delimiter characters in fixed order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delimiter {
    /// Vertical bar `|`.
    Pipe,
    /// Tab `\t`.
    Tab,
    /// Semicolon `;`.
    Semicolon,
}

impl Delimiter {
    /// All tracked delimiters in canonical index order.
    pub const ALL: [Self; DELIMITER_COUNT] = [Self::Pipe, Self::Tab, Self::Semicolon];

    /// ASCII byte of this delimiter.
    pub fn byte(self) -> u8 {
        match self {
            Self::Pipe => b'|',
            Self::Tab => b'\t',
            Self::Semicolon => b';',
        }
    }

    /// Canonical index of this delimiter.
    pub fn index(self) -> usize {
        match self {
            Self::Pipe => 0,
            Self::Tab => 1,
            Self::Semicolon => 2,
        }
    }
}

/// Frequency and per-line consistency of `|`, `\t` and `;`.
#[derive(Clone, Debug, PartialEq)]
pub struct DelimiterRhythm {
    /// Number of non-empty lines containing each delimiter at least once.
    pub line_counts: [u64; DELIMITER_COUNT],
    /// Number of lines whose count equals the modal count for that delimiter.
    pub consistent_counts: [u64; DELIMITER_COUNT],
    /// Per-delimiter histogram of delimiter counts per line; bucket `15` = `15+`.
    pub count_histograms: [[u32; MAX_DELIMITER_BUCKETS]; DELIMITER_COUNT],
    /// Delimiter with the most candidate lines (ties resolved in [`Delimiter::ALL`] order).
    pub dominant: Option<Delimiter>,
    /// Share of dominant-delimiter lines matching its modal count, `0.0..=1.0`.
    pub consistency: f64,
    /// Number of runs of at least three consecutive lines with equal counts.
    pub stable_runs: [u64; DELIMITER_COUNT],
}

/// Leading-whitespace profile of non-empty lines.
#[derive(Clone, Debug, PartialEq)]
pub struct IndentProfile {
    /// Histogram of indent depths in space-equivalent columns (bucket `31` = `31+`).
    pub depth_histogram: [u64; MAX_INDENT_DEPTH],
    /// Number of non-empty lines whose first leading character is a space.
    pub space_lines: u64,
    /// Number of non-empty lines whose first leading character is a tab.
    pub tab_lines: u64,
    /// Dominant leading-whitespace unit.
    pub unit: IndentUnit,
    /// Median absolute change of indent depth between adjacent non-empty lines
    /// (`0` for sibling lines), in space-equivalent columns.
    pub median_step: f64,
}

/// Kind of leading indentation found in the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndentUnit {
    /// No leading whitespace observed.
    None,
    /// Spaces only.
    Space,
    /// Tabs only.
    Tab,
    /// Both tabs and spaces observed.
    Mixed,
}

/// Bounded cluster of X-coordinates for coordinate-bearing formats (pdf/doc).
///
/// Empty for txt/csv/html. [`DocProfileBuilder::push_word_box`] is the online
/// entry point; the full median-gap clustering belongs to the tier-2 cascade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XCluster {
    /// Left edge of the cluster in coordinate units.
    pub x: u32,
    /// Width from `x` to the rightmost word assigned to this cluster.
    pub width: u32,
    /// Number of distinct `y` rows with a word in this cluster.
    pub lines: u32,
}

/// A word's coordinate box without any text payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WordBox {
    /// Left edge in coordinate units.
    pub x: u32,
    /// Vertical position in coordinate units (used to count distinct rows).
    pub y: u32,
    /// Box width in coordinate units.
    pub width: u32,
    /// Byte length of the word text; content itself is never stored.
    pub text_len: u32,
}

/// Quantized histogram of font sizes for coordinate-bearing formats.
#[derive(Clone, Debug, PartialEq)]
pub struct SizeHistogram {
    /// Counts per 4 pt bucket (bucket `31` = `124+ pt`).
    pub buckets: [u64; MAX_FONT_BUCKETS],
    /// Total number of font-size samples.
    pub samples: u64,
    /// Modal bucket index (ties resolved to the lowest index).
    pub dominant_bucket: Option<u16>,
}

/// List/numbering markers recognized at the start of trimmed lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    /// `- `
    BulletDash,
    /// `* `
    BulletStar,
    /// `+ `
    BulletPlus,
    /// `• `
    BulletDot,
    /// `1. `
    NumberedDot,
    /// `1) `
    NumberedParen,
    /// `a) `
    AlphaParen,
    /// `i. `
    RomanDot,
    /// `- [ ]` / `* [ ]`
    TaskUnchecked,
    /// `- [x]` / `* [X]`
    TaskChecked,
    /// `#`
    HashHeading,
}

impl Marker {
    /// Canonical index of this marker kind.
    pub fn index(self) -> usize {
        match self {
            Self::BulletDash => 0,
            Self::BulletStar => 1,
            Self::BulletPlus => 2,
            Self::BulletDot => 3,
            Self::NumberedDot => 4,
            Self::NumberedParen => 5,
            Self::AlphaParen => 6,
            Self::RomanDot => 7,
            Self::TaskUnchecked => 8,
            Self::TaskChecked => 9,
            Self::HashHeading => 10,
        }
    }
}

/// Counts of recognized structural markers; no marker text is stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarkerSet {
    /// Counts indexed by [`Marker::index`].
    pub counts: [u32; MARKER_COUNT],
}

impl MarkerSet {
    /// Number of occurrences of a specific marker kind.
    pub fn count(&self, marker: Marker) -> u32 {
        self.counts[marker.index()]
    }

    /// Total number of recognized markers.
    pub fn total(&self) -> u32 {
        self.counts.iter().sum()
    }

    /// Whether a marker kind occurred at least once.
    pub fn contains(&self, marker: Marker) -> bool {
        self.count(marker) > 0
    }
}

/// Distribution of line lengths in bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct WidthProfile {
    /// Bucket counts: `0` = empty, `1` = 1..8, …, `14` = 105..112, `15` = `113+`.
    pub buckets: [u64; MAX_WIDTH_BUCKETS],
    /// Number of lines accounted for (including blank lines).
    pub lines: u64,
    /// Shortest line length in bytes.
    pub min: u32,
    /// Longest line length in bytes.
    pub max: u32,
    /// Mean line length in bytes.
    pub mean: f64,
}

/// Constant-size summary of a document used by the structure detector.
#[derive(Clone, Debug, PartialEq)]
pub struct DocProfile {
    /// Layout version; see [`PROFILE_VERSION`].
    pub profile_version: u32,
    /// Format of the scanned input.
    pub format: FileFormat,
    /// `true` when the whole input was scanned; `false` for head-only online profiles.
    pub complete: bool,
    /// Number of lines accounted for.
    pub lines: u64,
    /// Number of input bytes accounted for.
    pub bytes: u64,
    /// Delimiter rhythm statistics.
    pub delimiter: DelimiterRhythm,
    /// Indentation statistics.
    pub indent: IndentProfile,
    /// Bounded X-coordinate clusters (empty for txt/csv/html).
    pub x_grid: Vec<XCluster>,
    /// Font-size histogram (empty for txt/csv/html).
    pub fonts: SizeHistogram,
    /// Recognized list/numbering markers.
    pub markers: MarkerSet,
    /// Encoding determined from the head sample and [`DecodeCfg::encoding`].
    pub encoding: Encoding,
    /// Line-width distribution.
    pub widths: WidthProfile,
}

impl DocProfile {
    /// Scans a [`ByteSource`] without loading the document into memory.
    ///
    /// For [`ByteSource::Mmap`] and [`ByteSource::Cursor`], a full streaming
    /// first pass is performed and the source position is restored afterwards,
    /// so a subsequent decode starts at the original position.
    ///
    /// For [`ByteSource::Reader`] (pipe/stdin) the stream cannot be re-read:
    /// only the replayable head (≤ [`ENCODING_SAMPLE_MAX_BYTES`]) is analyzed,
    /// no bytes are consumed from the caller's view, and the returned profile
    /// has [`complete = false`](Self::complete). Use [`DocProfileBuilder`] to
    /// continue the profile online while the main pass reads the stream.
    pub fn scan(
        source: &mut ByteSource,
        format: FileFormat,
        cfg: &DecodeCfg,
    ) -> Result<Self, DecodeError> {
        let head = source.read_head(ENCODING_SAMPLE_MAX_BYTES)?;
        let encoding = resolve_profile_encoding(&cfg.encoding, &head)?;

        let saved = match source {
            ByteSource::Mmap(cursor) => Some(cursor.position()),
            ByteSource::Cursor(cursor) => Some(cursor.position()),
            ByteSource::Reader(_) => None,
        };

        let mut builder = DocProfileBuilder::new(format, encoding);
        if saved.is_some() {
            let mut chunk = [0u8; SCAN_CHUNK_BYTES];
            loop {
                let count = source.read(&mut chunk).map_err(IoError::from)?;
                if count == 0 {
                    break;
                }
                builder.push_bytes(&chunk[..count]);
            }
        } else {
            builder.push_bytes(&head);
            builder.incomplete();
        }

        match (source, saved) {
            (ByteSource::Mmap(cursor), Some(position)) => cursor.set_position(position),
            (ByteSource::Cursor(cursor), Some(position)) => cursor.set_position(position),
            _ => {}
        }
        Ok(builder.finish())
    }
}

/// Online builder for [`DocProfile`] with fixed-size accumulators.
///
/// Feed chunks via [`push_bytes`](Self::push_bytes) (or complete lines via
/// [`push_line`](Self::push_line)), optionally add coordinate/font samples for
/// pdf/doc, and call [`finish`](Self::finish). No document text is retained:
/// only a bounded `[u8; PROFILE_LINE_CAP_BYTES]` tail buffer for lines split
/// across chunk boundaries.
#[derive(Debug)]
pub struct DocProfileBuilder {
    format: FileFormat,
    encoding: Encoding,
    complete: bool,
    lines: u64,
    bytes: u64,
    sum_width: u64,
    min_width: u32,
    max_width: u32,
    delim_hist: [[u32; MAX_DELIMITER_BUCKETS]; DELIMITER_COUNT],
    delim_runs: [u64; DELIMITER_COUNT],
    delim_run_len: [u32; DELIMITER_COUNT],
    delim_last_count: [u16; DELIMITER_COUNT],
    indent_depth: [u64; MAX_INDENT_DEPTH],
    indent_step: [u64; MAX_INDENT_DEPTH],
    last_depth: Option<u32>,
    space_lines: u64,
    tab_lines: u64,
    saw_space_indent: bool,
    saw_tab_indent: bool,
    marker_counts: [u32; MARKER_COUNT],
    width_buckets: [u64; MAX_WIDTH_BUCKETS],
    font_buckets: [u64; MAX_FONT_BUCKETS],
    font_samples: u64,
    x_grid: [XCluster; MAX_X_CLUSTERS],
    x_grid_len: usize,
    last_y: [i32; MAX_X_CLUSTERS],
    line_carry: [u8; PROFILE_LINE_CAP_BYTES],
    carry_len: usize,
    carry_full: bool,
    current_line_len: usize,
}

impl DocProfileBuilder {
    /// Starts a complete (full-stream) profile for `format` and `encoding`.
    pub fn new(format: FileFormat, encoding: Encoding) -> Self {
        Self {
            format,
            encoding,
            complete: true,
            lines: 0,
            bytes: 0,
            sum_width: 0,
            min_width: u32::MAX,
            max_width: 0,
            delim_hist: [[0; MAX_DELIMITER_BUCKETS]; DELIMITER_COUNT],
            delim_runs: [0; DELIMITER_COUNT],
            delim_run_len: [0; DELIMITER_COUNT],
            delim_last_count: [u16::MAX; DELIMITER_COUNT],
            indent_depth: [0; MAX_INDENT_DEPTH],
            indent_step: [0; MAX_INDENT_DEPTH],
            last_depth: None,
            space_lines: 0,
            tab_lines: 0,
            saw_space_indent: false,
            saw_tab_indent: false,
            marker_counts: [0; MARKER_COUNT],
            width_buckets: [0; MAX_WIDTH_BUCKETS],
            font_buckets: [0; MAX_FONT_BUCKETS],
            font_samples: 0,
            x_grid: [XCluster {
                x: 0,
                width: 0,
                lines: 0,
            }; MAX_X_CLUSTERS],
            x_grid_len: 0,
            last_y: [-1; MAX_X_CLUSTERS],
            line_carry: [0; PROFILE_LINE_CAP_BYTES],
            carry_len: 0,
            carry_full: false,
            current_line_len: 0,
        }
    }

    /// Marks the resulting profile as incomplete (head-only online scan).
    pub fn incomplete(&mut self) {
        self.complete = false;
    }

    /// Overrides the encoding tag recorded in the profile.
    pub fn set_encoding(&mut self, encoding: Encoding) {
        self.encoding = encoding;
    }

    /// Feeds an arbitrary byte chunk; lines split across calls are joined.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        self.bytes = self.bytes.saturating_add(bytes.len() as u64);
        for &byte in bytes {
            if byte == b'\n' {
                self.push_line_bytes();
                continue;
            }
            self.current_line_len = self.current_line_len.saturating_add(1);
            if !self.carry_full {
                if self.carry_len < PROFILE_LINE_CAP_BYTES {
                    self.line_carry[self.carry_len] = byte;
                    self.carry_len += 1;
                } else {
                    self.carry_full = true;
                }
            }
        }
    }

    /// Feeds one complete line without a trailing newline.
    ///
    /// Any pending partial line from prior [`push_bytes`](Self::push_bytes)
    /// calls is accounted for first.
    pub fn push_line(&mut self, line: &str) {
        if self.carry_len > 0 || self.carry_full {
            self.push_line_bytes();
        }
        self.push_bytes(line.as_bytes());
        if self.carry_len > 0 || self.carry_full {
            self.push_line_bytes();
        }
    }

    /// Adds a coordinate-bearing word box; text content is never stored.
    ///
    /// Words are assigned to the first sorted cluster whose range plus a fixed
    /// [`CLUSTER_TOLERANCE`] contains `word.x`; at most [`MAX_X_CLUSTERS`]
    /// clusters exist, after which the nearest cluster absorbs extra words.
    pub fn push_word_box(&mut self, word: WordBox) {
        let y = word.y.min(i32::MAX as u32) as i32;
        let mut target = None;
        for (index, cluster) in self.x_grid.iter().enumerate().take(self.x_grid_len) {
            let cluster = *cluster;
            if word.x >= cluster.x
                && word.x
                    <= cluster
                        .x
                        .saturating_add(cluster.width)
                        .saturating_add(CLUSTER_TOLERANCE)
            {
                target = Some(index);
                break;
            }
        }
        let index = match target {
            Some(index) => index,
            None if self.x_grid_len < MAX_X_CLUSTERS => {
                let position =
                    self.x_grid[..self.x_grid_len].partition_point(|cluster| cluster.x < word.x);
                if position < self.x_grid_len {
                    self.x_grid[position + 1..=self.x_grid_len]
                        .copy_within(0..self.x_grid_len - position, 1);
                    self.last_y[position + 1..=self.x_grid_len]
                        .copy_within(0..self.x_grid_len - position, 1);
                }
                self.x_grid[position] = XCluster {
                    x: word.x,
                    width: word.width,
                    lines: 1,
                };
                self.last_y[position] = y;
                self.x_grid_len += 1;
                return;
            }
            None => {
                let mut best = 0usize;
                let mut best_distance = u32::MAX;
                for (index, cluster) in self.x_grid.iter().enumerate().take(self.x_grid_len) {
                    let distance = word.x.abs_diff(cluster.x);
                    if distance < best_distance {
                        best_distance = distance;
                        best = index;
                    }
                }
                best
            }
        };
        let cluster = &mut self.x_grid[index];
        let end = word.x.saturating_add(word.width);
        cluster.width = cluster.width.max(end.saturating_sub(cluster.x));
        if self.last_y[index] != y {
            cluster.lines = cluster.lines.saturating_add(1);
            self.last_y[index] = y;
        }
    }

    /// Adds a font-size sample, quantized to 4 pt buckets.
    pub fn push_font_size(&mut self, size_pt: f32) {
        if !size_pt.is_finite() || size_pt < 0.0 {
            return;
        }
        let bucket = ((size_pt / 4.0) as usize).min(MAX_FONT_BUCKETS - 1);
        self.font_buckets[bucket] = self.font_buckets[bucket].saturating_add(1);
        self.font_samples = self.font_samples.saturating_add(1);
    }

    /// Finalizes the profile, accounting for a trailing line without LF.
    pub fn finish(mut self) -> DocProfile {
        if self.carry_len > 0 || self.carry_full {
            self.push_line_bytes();
        }
        let mut line_counts = [0u64; DELIMITER_COUNT];
        let mut consistent_counts = [0u64; DELIMITER_COUNT];
        for (index, histogram) in self.delim_hist.iter().enumerate() {
            let candidates = &histogram[1..];
            let total: u64 = candidates.iter().map(|&count| u64::from(count)).sum();
            line_counts[index] = total;
            let modal = if total > 0 {
                1 + modal_bucket(candidates)
            } else {
                0
            };
            consistent_counts[index] = u64::from(histogram[modal]);
        }
        let mut dominant = None;
        for delimiter in Delimiter::ALL {
            if line_counts[delimiter.index()]
                > dominant.map_or(0, |current: Delimiter| line_counts[current.index()])
            {
                dominant = Some(delimiter);
            }
        }
        let consistency = match dominant {
            Some(delimiter) if line_counts[delimiter.index()] > 0 => {
                consistent_counts[delimiter.index()] as f64 / line_counts[delimiter.index()] as f64
            }
            _ => 0.0,
        };
        let indent_unit = match (self.saw_tab_indent, self.saw_space_indent) {
            (true, true) => IndentUnit::Mixed,
            (true, false) => IndentUnit::Tab,
            (false, true) => IndentUnit::Space,
            (false, false) => IndentUnit::None,
        };
        let min_width = if self.lines == 0 { 0 } else { self.min_width };
        let mean = if self.lines == 0 {
            0.0
        } else {
            self.sum_width as f64 / self.lines as f64
        };
        DocProfile {
            profile_version: PROFILE_VERSION,
            format: self.format,
            complete: self.complete,
            lines: self.lines,
            bytes: self.bytes,
            delimiter: DelimiterRhythm {
                line_counts,
                consistent_counts,
                count_histograms: self.delim_hist,
                dominant,
                consistency,
                stable_runs: self.delim_runs,
            },
            indent: IndentProfile {
                depth_histogram: self.indent_depth,
                space_lines: self.space_lines,
                tab_lines: self.tab_lines,
                unit: indent_unit,
                median_step: weighted_median(&self.indent_step),
            },
            x_grid: self.x_grid[..self.x_grid_len].to_vec(),
            fonts: SizeHistogram {
                buckets: self.font_buckets,
                samples: self.font_samples,
                dominant_bucket: (self.font_samples > 0)
                    .then(|| modal_bucket(&self.font_buckets) as u16),
            },
            markers: MarkerSet {
                counts: self.marker_counts,
            },
            encoding: self.encoding,
            widths: WidthProfile {
                buckets: self.width_buckets,
                lines: self.lines,
                min: min_width,
                max: self.max_width,
                mean,
            },
        }
    }

    fn push_line_bytes(&mut self) {
        let full_len = self.current_line_len.min(u32::MAX as usize) as u32;
        self.current_line_len = 0;
        self.lines = self.lines.saturating_add(1);
        self.sum_width = self.sum_width.saturating_add(u64::from(full_len));
        self.width_buckets[width_bucket(full_len)] =
            self.width_buckets[width_bucket(full_len)].saturating_add(1);
        self.min_width = self.min_width.min(full_len);
        self.max_width = self.max_width.max(full_len);

        let line = &self.line_carry[..self.carry_len];
        let analyzed = line;
        self.carry_len = 0;
        self.carry_full = false;
        if analyzed.iter().all(|&byte| is_blank_byte(byte)) {
            return;
        }

        let start = analyzed
            .iter()
            .position(|&byte| !matches!(byte, b' ' | b'\t'))
            .unwrap_or(analyzed.len());
        let mut depth = 0u32;
        for &byte in &analyzed[..start] {
            if byte == b'\t' {
                self.saw_tab_indent = true;
                depth = depth.saturating_add(INDENT_TAB_COLUMNS);
            } else {
                self.saw_space_indent = true;
                depth = depth.saturating_add(1);
            }
        }
        match analyzed.first() {
            Some(b'\t') => self.tab_lines = self.tab_lines.saturating_add(1),
            Some(b' ') => self.space_lines = self.space_lines.saturating_add(1),
            _ => {}
        }
        let depth_bucket = (depth as usize).min(MAX_INDENT_DEPTH - 1);
        self.indent_depth[depth_bucket] = self.indent_depth[depth_bucket].saturating_add(1);
        if let Some(previous) = self.last_depth {
            let delta = depth.abs_diff(previous) as usize;
            let step_bucket = delta.min(MAX_INDENT_DEPTH - 1);
            self.indent_step[step_bucket] = self.indent_step[step_bucket].saturating_add(1);
        }
        self.last_depth = Some(depth);

        let mut counts = [0u32; DELIMITER_COUNT];
        let mut offset = 0usize;
        while let Some(found) = memchr::memchr3(b'|', b'\t', b';', &analyzed[offset..]) {
            let position = offset + found;
            match analyzed[position] {
                b'|' => {
                    let mut backslashes = 0usize;
                    let mut index = position;
                    while index > 0 && analyzed[index - 1] == b'\\' {
                        backslashes += 1;
                        index -= 1;
                    }
                    if backslashes % 2 == 0 {
                        counts[Delimiter::Pipe.index()] += 1;
                    }
                }
                b'\t' => counts[Delimiter::Tab.index()] += 1,
                b';' => counts[Delimiter::Semicolon.index()] += 1,
                _ => {}
            }
            offset = position + 1;
        }
        for delimiter in Delimiter::ALL {
            let index = delimiter.index();
            let count = counts[index];
            let bucket = (count as usize).min(MAX_DELIMITER_BUCKETS - 1);
            self.delim_hist[index][bucket] = self.delim_hist[index][bucket].saturating_add(1);
            if count == 0 {
                self.delim_last_count[index] = u16::MAX;
                self.delim_run_len[index] = 0;
                continue;
            }
            let count_u16 = count.min(u16::MAX as u32 - 1) as u16;
            if self.delim_last_count[index] == count_u16 {
                self.delim_run_len[index] = self.delim_run_len[index].saturating_add(1);
            } else {
                self.delim_last_count[index] = count_u16;
                self.delim_run_len[index] = 1;
            }
            if self.delim_run_len[index] == 3 {
                self.delim_runs[index] = self.delim_runs[index].saturating_add(1);
            }
        }

        if let Some(marker) = detect_marker(&analyzed[start..]) {
            self.marker_counts[marker.index()] =
                self.marker_counts[marker.index()].saturating_add(1);
        }
    }
}

fn is_blank_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | 0x0B | 0x0C)
}

fn width_bucket(len: u32) -> usize {
    if len == 0 {
        0
    } else {
        ((len as usize - 1) / 8 + 1).min(MAX_WIDTH_BUCKETS - 1)
    }
}

fn modal_bucket<T: Copy + Ord>(histogram: &[T]) -> usize {
    let mut best = 0usize;
    let mut best_count = histogram[0];
    for (index, &count) in histogram.iter().enumerate().skip(1) {
        if count > best_count {
            best_count = count;
            best = index;
        }
    }
    best
}

fn weighted_median(histogram: &[u64]) -> f64 {
    let total: u64 = histogram.iter().sum();
    if total == 0 {
        return 0.0;
    }
    let target = total.div_ceil(2);
    let mut seen = 0u64;
    for (index, &count) in histogram.iter().enumerate() {
        seen = seen.saturating_add(count);
        if seen >= target {
            return index as f64;
        }
    }
    0.0
}

fn followed_by_whitespace(line: &[u8], index: usize) -> bool {
    matches!(line.get(index), Some(b' ') | Some(b'\t') | None)
}

fn detect_marker(line: &[u8]) -> Option<Marker> {
    if line.starts_with(b"#") {
        return Some(Marker::HashHeading);
    }
    let (bullet, prefix_len) = if line.starts_with(b"- ") || line.starts_with(b"-\t") {
        (Some(Marker::BulletDash), 1)
    } else if line.starts_with(b"* ") || line.starts_with(b"*\t") {
        (Some(Marker::BulletStar), 1)
    } else if line.starts_with(b"+ ") || line.starts_with(b"+\t") {
        (Some(Marker::BulletPlus), 1)
    } else if line.starts_with("\u{2022} ".as_bytes()) || line.starts_with("\u{2022}\t".as_bytes())
    {
        (Some(Marker::BulletDot), "\u{2022}".len())
    } else {
        (None, 0)
    };
    if let Some(marker) = bullet {
        let mut rest = &line[prefix_len..];
        while rest
            .first()
            .is_some_and(|&byte| byte == b' ' || byte == b'\t')
        {
            rest = &rest[1..];
        }
        if rest.starts_with(b"[ ]") && followed_by_whitespace(rest, 3) {
            return Some(Marker::TaskUnchecked);
        }
        if (rest.starts_with(b"[x]") || rest.starts_with(b"[X]")) && followed_by_whitespace(rest, 3)
        {
            return Some(Marker::TaskChecked);
        }
        return Some(marker);
    }

    let digits = line.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if (1..=3).contains(&digits) {
        match line.get(digits) {
            Some(b'.') if followed_by_whitespace(line, digits + 1) => {
                return Some(Marker::NumberedDot);
            }
            Some(b')') if followed_by_whitespace(line, digits + 1) => {
                return Some(Marker::NumberedParen);
            }
            _ => {}
        }
    }
    if line.len() >= 2
        && line[0].is_ascii_alphabetic()
        && line[1] == b')'
        && followed_by_whitespace(line, 2)
    {
        return Some(Marker::AlphaParen);
    }
    let roman = line
        .iter()
        .take_while(|byte| matches!(byte, b'i' | b'v' | b'x' | b'l' | b'c' | b'd' | b'm'))
        .count();
    if roman > 0 && line.get(roman) == Some(&b'.') && followed_by_whitespace(line, roman + 1) {
        return Some(Marker::RomanDot);
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use crate::EncodingChoice;

    use super::*;

    fn profile_of(text: &str, format: FileFormat) -> DocProfile {
        let mut source = ByteSource::from_cursor(text.as_bytes().to_vec());
        DocProfile::scan(&mut source, format, &DecodeCfg::default()).expect("scan")
    }

    #[test]
    fn profile_size_is_bounded_by_a_constant() {
        assert!(
            std::mem::size_of::<DocProfile>() <= PROFILE_MAX_SIZE_BYTES,
            "DocProfile is {} bytes, cap is {}",
            std::mem::size_of::<DocProfile>(),
            PROFILE_MAX_SIZE_BYTES
        );
        assert_eq!(PROFILE_VERSION, 1);
    }

    #[test]
    fn delimiter_rhythm_tracks_consistency_and_escapes() {
        let consistent = "a | b | c\nd | e | f\ng | h | i\nplain\n";
        let profile = profile_of(consistent, FileFormat::Txt);
        assert_eq!(profile.delimiter.dominant, Some(Delimiter::Pipe));
        assert_eq!(profile.delimiter.line_counts[0], 3);
        assert_eq!(profile.delimiter.consistent_counts[0], 3);
        assert_eq!(profile.delimiter.consistency, 1.0);
        assert_eq!(profile.delimiter.stable_runs[0], 1);
        assert_eq!(profile.delimiter.count_histograms[0][2], 3);

        let mixed = "a | b\nc | d | e\nf ; g\nh\ti\n";
        let profile = profile_of(mixed, FileFormat::Txt);
        assert_eq!(profile.delimiter.dominant, Some(Delimiter::Pipe));
        assert!(profile.delimiter.consistency < 1.0);
        assert_eq!(profile.delimiter.stable_runs[0], 0);

        let escaped = "a \\| b\nc \\| d\n";
        let profile = profile_of(escaped, FileFormat::Txt);
        assert_eq!(profile.delimiter.line_counts[0], 0);
    }

    #[test]
    fn indent_profile_detects_median_step_and_unit() {
        let text = "root\n  child\n    grandchild\n  child\n";
        let profile = profile_of(text, FileFormat::Txt);
        assert_eq!(profile.indent.unit, IndentUnit::Space);
        assert_eq!(profile.indent.space_lines, 3);
        assert_eq!(profile.indent.tab_lines, 0);
        assert_eq!(profile.indent.median_step, 2.0);
        assert_eq!(profile.indent.depth_histogram[0], 1);
        assert_eq!(profile.indent.depth_histogram[2], 2);

        let tabs = "root\n\tchild\n\t\tgrandchild\n";
        let profile = profile_of(tabs, FileFormat::Txt);
        assert_eq!(profile.indent.unit, IndentUnit::Tab);
        assert_eq!(profile.indent.tab_lines, 2);
        assert_eq!(profile.indent.median_step, 4.0);

        let mixed = " \tchild\n  child\n";
        let profile = profile_of(mixed, FileFormat::Txt);
        assert_eq!(profile.indent.unit, IndentUnit::Mixed);
    }

    #[test]
    fn markers_and_widths_are_recorded() {
        let text =
            "# Title\n- one\n  * two\n1. three\n- [x] done\n- [ ] todo\na) alpha\niv. roman\n";
        let profile = profile_of(text, FileFormat::Txt);
        assert_eq!(profile.markers.count(Marker::HashHeading), 1);
        assert_eq!(profile.markers.count(Marker::BulletDash), 1);
        assert_eq!(profile.markers.count(Marker::BulletStar), 1);
        assert_eq!(profile.markers.count(Marker::NumberedDot), 1);
        assert_eq!(profile.markers.count(Marker::TaskChecked), 1);
        assert_eq!(profile.markers.count(Marker::TaskUnchecked), 1);
        assert_eq!(profile.markers.count(Marker::AlphaParen), 1);
        assert_eq!(profile.markers.count(Marker::RomanDot), 1);
        assert_eq!(profile.markers.total(), 8);
        assert_eq!(profile.widths.lines, 8);
        assert_eq!(profile.widths.min, 5);
        assert_eq!(profile.widths.max, 10);
        assert!(profile.widths.mean > 0.0);
        assert_eq!(profile.widths.buckets[1], 5);
        assert_eq!(profile.widths.buckets[2], 3);
    }

    #[test]
    fn encoding_bom_and_explicit_choice_are_recorded() {
        let mut utf16 = vec![0xFF, 0xFE];
        for unit in "hello".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let mut source = ByteSource::from_cursor(utf16);
        let profile =
            DocProfile::scan(&mut source, FileFormat::Txt, &DecodeCfg::default()).expect("scan");
        assert_eq!(profile.encoding, Encoding::Utf16Le);

        let cfg = DecodeCfg {
            encoding: EncodingChoice::Windows1251,
            ..DecodeCfg::default()
        };
        let mut source = ByteSource::from_cursor(b"plain".to_vec());
        let profile = DocProfile::scan(&mut source, FileFormat::Txt, &cfg).expect("scan");
        assert_eq!(profile.encoding, Encoding::Windows1251);
    }

    #[test]
    fn word_boxes_and_font_sizes_are_bounded_and_contain_no_text() {
        let mut builder = DocProfileBuilder::new(FileFormat::Txt, Encoding::Utf8);
        for row in 0..40u32 {
            for col in 0..40u32 {
                builder.push_word_box(WordBox {
                    x: col * 20,
                    y: row,
                    width: 8,
                    text_len: 3,
                });
            }
            builder.push_font_size(12.0 + (row % 3) as f32 * 4.0);
        }
        let profile = builder.finish();
        assert_eq!(profile.x_grid.len(), MAX_X_CLUSTERS);
        assert!(profile.x_grid.iter().all(|cluster| cluster.lines == 40));
        assert_eq!(profile.fonts.samples, 40);
        assert_eq!(profile.fonts.dominant_bucket, Some(3));
        assert!(!profile.x_grid.is_empty());
        assert_eq!(profile.format, FileFormat::Txt);
        assert!(profile.complete);
    }

    #[test]
    fn profile_is_deterministic_and_identical_for_mmap_and_online_stream() {
        let mut text = String::new();
        for index in 0..500 {
            text.push_str(&format!("{index} | value | other\n  - item {index}\n"));
        }
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        std::io::Write::write_all(&mut file, text.as_bytes()).expect("write");
        let mut mmap_source = ByteSource::from_path(file.path(), 0).expect("mmap");
        assert!(matches!(mmap_source, ByteSource::Mmap(_)));
        let first = DocProfile::scan(&mut mmap_source, FileFormat::Txt, &DecodeCfg::default())
            .expect("mmap scan");
        let second = DocProfile::scan(&mut mmap_source, FileFormat::Txt, &DecodeCfg::default())
            .expect("repeated mmap scan");
        assert_eq!(first, second);
        assert!(first.complete);
        assert_eq!(first.lines, 1000);

        let mut online = DocProfileBuilder::new(first.format, first.encoding);
        for chunk in text.as_bytes().chunks(97) {
            online.push_bytes(chunk);
        }
        assert_eq!(online.finish(), first);
    }

    #[test]
    fn reader_scan_is_head_only_and_replays_every_byte() {
        let mut text = String::new();
        for index in 0..2000 {
            text.push_str(&format!(
                "row {index} | a | b | c | d | e | f | g | h | i | j | k | l | m | n | o | p\n"
            ));
        }
        let bytes = text.into_bytes();
        let mut source = ByteSource::from_reader(Box::new(Cursor::new(bytes.clone())), 0);
        let profile = DocProfile::scan(&mut source, FileFormat::Txt, &DecodeCfg::default())
            .expect("reader scan");
        assert!(!profile.complete);
        assert!(profile.bytes <= ENCODING_SAMPLE_MAX_BYTES as u64);
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).expect("read after scan");
        assert_eq!(rest, bytes);
    }

    #[test]
    fn instrumented_reader_stays_bounded_and_replays_the_head() {
        use std::fs::File;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        struct Instrumented {
            inner: File,
            total: Arc<AtomicUsize>,
            max_read: Arc<AtomicUsize>,
        }

        impl Read for Instrumented {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let count = self.inner.read(buf)?;
                self.total.fetch_add(count, Ordering::SeqCst);
                self.max_read.fetch_max(count, Ordering::SeqCst);
                Ok(count)
            }
        }

        let mut text = String::new();
        for index in 0..8000 {
            text.push_str(&format!("{index} | a | b | c | d | e | f | g | h | i\n"));
        }
        let bytes = text.into_bytes();
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        std::io::Write::write_all(&mut file, &bytes).expect("write");

        let total = Arc::new(AtomicUsize::new(0));
        let max_read = Arc::new(AtomicUsize::new(0));
        let reader = Instrumented {
            inner: File::open(file.path()).expect("open"),
            total: Arc::clone(&total),
            max_read: Arc::clone(&max_read),
        };
        let mut source = ByteSource::from_reader(Box::new(reader), 1024 * 1024);
        let profile = DocProfile::scan(&mut source, FileFormat::Txt, &DecodeCfg::default())
            .expect("reader scan");
        assert!(!profile.complete);
        assert!(profile.bytes <= ENCODING_SAMPLE_MAX_BYTES as u64);
        assert!(max_read.load(Ordering::SeqCst) <= 1024 * 1024);
        assert!(total.load(Ordering::SeqCst) <= 1024 * 1024);
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).expect("read full stream");
        assert_eq!(rest, bytes);
    }

    #[test]
    fn growing_input_does_not_grow_profile_size() {
        let mut small = DocProfileBuilder::new(FileFormat::Csv, Encoding::Utf8);
        let mut large = DocProfileBuilder::new(FileFormat::Csv, Encoding::Utf8);
        let chunk = b"alpha,beta,gamma,delta,epsilon\n";
        for _ in 0..(1024 * 1024 / chunk.len()) {
            small.push_bytes(chunk);
        }
        for _ in 0..(100 * 1024 * 1024 / chunk.len()) {
            large.push_bytes(chunk);
        }
        let small = small.finish();
        let large = large.finish();
        assert_eq!(std::mem::size_of_val(&small), std::mem::size_of_val(&large));
        assert_eq!(small.delimiter.dominant, large.delimiter.dominant);
        assert_eq!(small.delimiter.consistency, large.delimiter.consistency);
        assert_eq!(small.indent.unit, large.indent.unit);
        assert_eq!(small.widths.min, large.widths.min);
        assert_eq!(small.widths.max, large.widths.max);
        assert_eq!(small.widths.mean, large.widths.mean);
        let expected_lines = (100 * 1024 * 1024 / chunk.len()) as u64;
        assert_eq!(large.lines, expected_lines);
        assert_eq!(large.bytes, expected_lines * chunk.len() as u64);
    }

    #[test]
    fn long_lines_are_bounded_in_analysis_but_counted_in_widths() {
        let long = format!("{}\n", "x".repeat(10_000));
        let mut builder = DocProfileBuilder::new(FileFormat::Txt, Encoding::Utf8);
        builder.push_line(&long);
        let profile = builder.finish();
        assert_eq!(profile.widths.max, 10_000);
        assert_eq!(profile.widths.buckets[MAX_WIDTH_BUCKETS - 1], 1);
        assert_eq!(profile.lines, 1);
    }

    #[test]
    fn profile_contains_no_document_text() {
        let text = "unique_secret_marker_12345 | another_secret_67890\n";
        let profile = profile_of(text, FileFormat::Txt);
        let serialized = format!("{profile:?}");
        assert!(!serialized.contains("unique_secret_marker"));
        assert!(!serialized.contains("another_secret"));
        assert!(profile.x_grid.is_empty());
        assert_eq!(profile.fonts.samples, 0);
        assert_eq!(profile.fonts.dominant_bucket, None);
        assert_eq!(profile.indent.unit, IndentUnit::None);
        assert_eq!(profile.delimiter.dominant, Some(Delimiter::Pipe));
    }
}
