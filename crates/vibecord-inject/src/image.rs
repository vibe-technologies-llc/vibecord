use std::{
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

#[cfg(any(target_os = "linux", test))]
use std::fs;

use iced_x86::Instruction;

#[cfg(windows)]
mod windows;

use crate::{
    functions::{Functions, Memory},
    memo::{Identity, Memo, Query},
    parts,
    scan::{FindResult, Pattern},
    shape::{Match, Shape, decode_function},
};

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("resolving the running executable path failed")]
    Executable(#[source] io::Error),
    #[error("reading {path} failed")]
    ReadMaps {
        path: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("the running executable {path} has no executable mapping")]
    NoExecutableMapping { path: PathBuf },
    #[error("the running executable has invalid PE metadata: {reason}")]
    InvalidPortableExecutable { reason: &'static str },
    #[error("the injection engine does not support this platform")]
    UnsupportedPlatform,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub range: Range<usize>,
    pub writable: bool,
    pub executable: bool,
}

impl Segment {
    #[cfg(any(target_os = "linux", test))]
    fn parse(line: &str, want_path: &str) -> Option<Self> {
        let mut fields = line.splitn(6, ' ').filter(|field| !field.is_empty());

        let addresses = fields.next()?;
        let permissions = fields.next()?;
        let path = line
            .rsplit_once("  ")
            .map(|(_, path)| path.trim())
            .filter(|path| !path.is_empty());

        if path != Some(want_path) {
            return None;
        }

        let (start, end) = addresses.split_once('-')?;
        let start = usize::from_str_radix(start, 16).ok()?;
        let end = usize::from_str_radix(end, 16).ok()?;
        let permissions = permissions.as_bytes();

        Some(Self {
            range: start..end,
            writable: permissions.get(1) == Some(&b'w'),
            executable: permissions.get(2) == Some(&b'x'),
        })
    }
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_maps(contents: &str, want_path: &str) -> Vec<Segment> {
    contents
        .lines()
        .filter_map(|line| Segment::parse(line, want_path))
        .collect()
}

#[derive(Debug)]
pub struct MainImage {
    path: PathBuf,
    executable: Vec<Range<usize>>,
    data: Vec<Range<usize>>,
    span: Range<usize>,
    leas_by_target: OnceLock<Vec<(usize, usize)>>,
    calls_by_slot: OnceLock<Vec<(usize, usize)>>,
    words_by_value: OnceLock<Vec<(usize, usize)>>,
    functions: OnceLock<Option<Functions>>,
    memo: Option<Memo>,
}

const LOCATION_REACH: usize = 0x100;
const LEA_LEN: usize = 7;
const LEA_OPCODE: u8 = 0x8d;
const RIP_RELATIVE_MODRM_MASK: u8 = 0xc7;
const RIP_RELATIVE_MODRM: u8 = 0x05;
const INDIRECT_CALL: [u8; 2] = [0xff, 0x15];
const INDIRECT_CALL_LEN: usize = 6;
const FUNCTIONS_A_TURN: usize = 4096;

impl Memory for MainImage {
    fn read(&self, address: usize, len: usize) -> Option<&'static [u8]> {
        Self::within(&self.data, address, len)
    }
}

fn is_wide_rex(byte: u8) -> bool {
    byte & 0xf8 == 0x48 && byte & 0x02 == 0
}

fn longest_path_part(path: &[u8]) -> Option<(usize, &[u8])> {
    let mut longest = None;
    let mut start = 0;

    for end in 0..=path.len() {
        if end != path.len() && path[end] != b'/' {
            continue;
        }

        let part = &path[start..end];

        if longest.is_none_or(|(_, longest): (usize, &[u8])| part.len() > longest.len()) {
            longest = Some((start, part));
        }

        start = end + 1;
    }

    longest.filter(|(_, part)| !part.is_empty())
}

fn path_matches(authored: &[u8], found: &[u8]) -> bool {
    authored.len() == found.len()
        && authored.iter().zip(found).all(|(&authored, &found)| {
            authored == found || (authored == b'/' && matches!(found, b'/' | b'\\'))
        })
}

pub fn rip_lea_targets(code: &[u8], base: usize, mut found: impl FnMut(usize, usize)) {
    if code.len() < LEA_LEN {
        return;
    }

    for at in memchr::memchr_iter(LEA_OPCODE, &code[1..=code.len() - LEA_LEN + 1]) {
        let [rex, _, modrm, ..] = code[at..at + 3] else {
            continue;
        };

        if !is_wide_rex(rex) || modrm & RIP_RELATIVE_MODRM_MASK != RIP_RELATIVE_MODRM {
            continue;
        }

        let displacement =
            i32::from_le_bytes([code[at + 3], code[at + 4], code[at + 5], code[at + 6]]);
        let next = base + at + LEA_LEN;

        found(base + at, next.wrapping_add_signed(displacement as isize));
    }
}

pub fn rip_call_slots(code: &[u8], base: usize, mut found: impl FnMut(usize, usize)) {
    if code.len() < INDIRECT_CALL_LEN {
        return;
    }

    for at in memchr::memmem::find_iter(&code[..=code.len() - INDIRECT_CALL_LEN], &INDIRECT_CALL) {
        let displacement =
            i32::from_le_bytes([code[at + 2], code[at + 3], code[at + 4], code[at + 5]]);
        let next = base + at + INDIRECT_CALL_LEN;

        found(base + at, next.wrapping_add_signed(displacement as isize));
    }
}

impl MainImage {
    #[cfg(target_os = "linux")]
    pub fn current() -> Result<Self, ImageError> {
        let path = fs::read_link("/proc/self/exe").map_err(ImageError::Executable)?;
        let maps =
            fs::read_to_string("/proc/self/maps").map_err(|source| ImageError::ReadMaps {
                path: "/proc/self/maps",
                source,
            })?;

        Self::from_maps(path, &maps)
    }

    #[cfg(windows)]
    pub fn current() -> Result<Self, ImageError> {
        let (path, segments) = windows::current()?;

        Self::from_segments(path, &segments)
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn current() -> Result<Self, ImageError> {
        Err(ImageError::UnsupportedPlatform)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn from_maps(path: PathBuf, maps: &str) -> Result<Self, ImageError> {
        let want = path.to_string_lossy();

        let segments = parse_maps(maps, &want);

        Self::from_segments(path, &segments)
    }

    pub(crate) fn from_segments(path: PathBuf, segments: &[Segment]) -> Result<Self, ImageError> {
        let executable: Vec<Range<usize>> = segments
            .iter()
            .filter(|segment| segment.executable)
            .map(|segment| segment.range.clone())
            .collect();
        let data: Vec<Range<usize>> = segments
            .iter()
            .filter(|segment| !segment.executable && !segment.writable)
            .map(|segment| segment.range.clone())
            .collect();

        if executable.is_empty() {
            return Err(ImageError::NoExecutableMapping { path });
        }

        let mapped = executable.iter().chain(&data);
        let start = mapped.clone().map(|range| range.start).min().unwrap_or(0);
        let end = mapped.map(|range| range.end).max().unwrap_or(0);

        Ok(Self {
            path,
            executable,
            data,
            span: start..end,
            leas_by_target: OnceLock::new(),
            calls_by_slot: OnceLock::new(),
            words_by_value: OnceLock::new(),
            functions: OnceLock::new(),
            memo: None,
        })
    }

    pub fn remembering(mut self, cache: PathBuf) -> Self {
        if let Ok(identity) = Identity::of(&self.path) {
            self.memo = Some(Memo::open(cache, identity));
        }

        self
    }

    #[cfg(test)]
    pub(crate) fn with_functions(mut self, functions: Vec<Range<usize>>) -> Self {
        self.functions = OnceLock::from(Some(Functions::Listed(functions.leak())));

        self
    }

    pub fn prepare(&self) {
        if self.memo.as_ref().is_some_and(Memo::is_warm) {
            return;
        }

        std::thread::scope(|scope| {
            scope.spawn(|| self.leas_by_target.get_or_init(|| self.index_leas()));
            scope.spawn(|| self.calls_by_slot.get_or_init(|| self.index_calls()));
            self.words_by_value.get_or_init(|| self.index_words());
        });
    }

    pub fn save_memo(&self) -> Result<(), io::Error> {
        self.memo.as_ref().map_or(Ok(()), Memo::save)
    }

    fn relative(&self, address: usize) -> Option<usize> {
        self.span
            .contains(&address)
            .then(|| address - self.span.start)
    }

    pub fn offset_of(&self, address: usize) -> usize {
        address.saturating_sub(self.span.start)
    }

    fn relative_all(&self, addresses: &[usize]) -> Option<Vec<usize>> {
        let mut relative = addresses
            .iter()
            .map(|&address| self.relative(address))
            .collect::<Option<Vec<usize>>>()?;

        relative.sort_unstable();
        relative.dedup();

        Some(relative)
    }

    fn remembered(
        &self,
        query: Option<Query>,
        scan: impl FnOnce() -> Vec<usize>,
        holds: impl Fn(usize) -> bool,
    ) -> Vec<usize> {
        let (Some(memo), Some(query)) = (&self.memo, query) else {
            return scan();
        };
        let base = self.span.start;

        if let Some(relative) = memo.recall(&query).filter(|sites| !sites.is_empty()) {
            let sites: Option<Vec<usize>> = relative
                .iter()
                .map(|&offset| base.checked_add(offset).filter(|&site| holds(site)))
                .collect();

            if let Some(sites) = sites {
                memo.keep(query, relative, false);
                return sites;
            }

            memo.distrust();
        }

        let sites = scan();

        // An empty scan can be caused by a partial process start or a newly
        // supported image layout.  Treat it as a miss so the next launch can
        // discover the target instead of making that transient failure stick
        // for the lifetime of this executable version.
        if !sites.is_empty() {
            memo.keep(
                query,
                sites.iter().map(|site| site.wrapping_sub(base)).collect(),
                true,
            );
        }

        sites
    }

    pub fn find_data(&self, needle: &[u8]) -> Vec<usize> {
        let sites = self.recall_data(needle);

        // Rust source-location anchors use `/` in the source tree, but the
        // Windows Phoenix build can preserve a mix of `/` and `\\` in the
        // same path. Keep the authored anchor canonical, but accept either
        // separator at each source-path boundary. Its cache key is separate
        // from an exact data scan, so both forms continue to validate before
        // reuse.
        let sites = if sites.is_empty() && needle.contains(&b'/') {
            self.recall_path_data(needle)
        } else {
            sites
        };

        if sites.is_empty() {
            parts::lose_text(needle);
        }

        sites
    }

    fn recall_data(&self, needle: &[u8]) -> Vec<usize> {
        self.remembered(
            Some(Query::Data {
                needle: needle.to_vec(),
            }),
            || self.scan_data(needle),
            |site| Self::within(&self.data, site, needle.len()) == Some(needle),
        )
    }

    fn recall_path_data(&self, needle: &[u8]) -> Vec<usize> {
        self.remembered(
            Some(Query::DataPath {
                needle: needle.to_vec(),
            }),
            || self.scan_path_data(needle),
            |site| {
                Self::within(&self.data, site, needle.len())
                    .is_some_and(|found| path_matches(needle, found))
            },
        )
    }

    fn scan_path_data(&self, needle: &[u8]) -> Vec<usize> {
        let Some((anchor_at, anchor)) = longest_path_part(needle) else {
            return Vec::new();
        };

        let mut sites: Vec<usize> = self
            .scan_data(anchor)
            .into_iter()
            .filter_map(|site| site.checked_sub(anchor_at))
            .filter(|&site| {
                Self::within(&self.data, site, needle.len())
                    .is_some_and(|found| path_matches(needle, found))
            })
            .collect();

        sites.sort_unstable();
        sites.dedup();
        sites
    }

    fn scan_data(&self, needle: &[u8]) -> Vec<usize> {
        const PIECE: usize = 16 << 20;

        if needle.is_empty() {
            return Vec::new();
        }

        let finder = memchr::memmem::Finder::new(needle);
        let pieces = self.data.iter().flat_map(|range| {
            range
                .clone()
                .step_by(PIECE)
                .map(move |start| (range, start..(start + PIECE).min(range.end)))
        });

        let starts: Vec<usize> = std::thread::scope(|scope| {
            let workers: Vec<_> = pieces
                .map(|(range, piece)| {
                    let finder = &finder;

                    scope.spawn(move || {
                        let reach = (piece.end + needle.len() - 1).min(range.end);
                        let haystack =
                            &Self::region(range)[piece.start - range.start..reach - range.start];

                        let mut found = Vec::new();
                        let mut from = 0;

                        while let Some(at) = haystack.get(from..).and_then(|rest| finder.find(rest))
                            && from + at < piece.len()
                        {
                            found.push(piece.start + from + at);
                            from += at + 1;
                        }

                        found
                    })
                })
                .collect();

            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap_or_default())
                .collect()
        });

        let mut sites: Vec<usize> = Vec::new();

        for start in starts {
            let apart = sites.last().is_none_or(|&last| {
                start >= last + needle.len()
                    || !self
                        .data
                        .iter()
                        .any(|range| range.contains(&last) && range.contains(&start))
            });

            if apart {
                sites.push(start);
            }
        }

        sites
    }

    pub fn word_at(&self, address: usize) -> Option<usize> {
        let bytes = self.readable(address, size_of::<usize>())?;

        Some(usize::from_le_bytes(bytes.try_into().ok()?))
    }

    pub fn locations_naming(&self, source: &[u8]) -> Vec<usize> {
        self.find_data(source)
            .into_iter()
            .flat_map(|found| {
                let end = found + source.len();

                self.words_within(found.saturating_sub(LOCATION_REACH)..found + 1)
                    .into_iter()
                    .filter(move |&location| {
                        let start = self.word_at(location);
                        let len = self.word_at(location + size_of::<usize>());

                        start
                            .zip(len)
                            .is_some_and(|(start, len)| start + len == end)
                    })
            })
            .collect()
    }

    pub fn words_within(&self, values: Range<usize>) -> Vec<usize> {
        let word = size_of::<usize>();
        let query = self.relative(values.start).and_then(|from| {
            (values.end <= self.span.end).then(|| Query::Words {
                from,
                to: values.end.saturating_sub(self.span.start),
            })
        });

        self.remembered(
            query,
            || self.scan_words(values.clone()),
            |site| {
                site % word == 0
                    && Self::within(&self.data, site, word)
                        .and_then(|bytes| bytes.try_into().ok())
                        .is_some_and(|bytes| values.contains(&usize::from_le_bytes(bytes)))
            },
        )
    }

    fn scan_words(&self, values: Range<usize>) -> Vec<usize> {
        if values.start < self.span.start || values.end > self.span.end {
            return self
                .words_where(|value| values.contains(&value))
                .into_iter()
                .map(|(_, site)| site)
                .collect();
        }

        let words = self.words_by_value.get_or_init(|| self.index_words());
        let first = words.partition_point(|&(value, _)| value < values.start);

        let mut sites: Vec<usize> = words[first..]
            .iter()
            .take_while(|&&(value, _)| value < values.end)
            .map(|&(_, site)| site)
            .collect();

        sites.sort_unstable();

        sites
    }

    fn index_words(&self) -> Vec<(usize, usize)> {
        let mut words = self.words_where(|value| self.span.contains(&value));

        words.sort_unstable();

        words
    }

    fn words_where(&self, wanted: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
        let word = size_of::<usize>();
        let mut found = Vec::new();

        for range in &self.data {
            let skip = range.start.next_multiple_of(word) - range.start;
            let words = Self::region(range)
                .get(skip..)
                .unwrap_or_default()
                .chunks_exact(word);

            for (index, bytes) in words.enumerate() {
                let value = usize::from_le_bytes(bytes.try_into().unwrap_or_default());

                if wanted(value) {
                    found.push((value, range.start + skip + index * word));
                }
            }
        }

        found
    }

    pub fn lea_references(&self, targets: &[usize]) -> Vec<usize> {
        self.remembered(
            self.relative_all(targets)
                .map(|targets| Query::Leas { targets }),
            || self.scan_leas(targets),
            |site| {
                self.code(site, LEA_LEN).is_some_and(|code| {
                    let mut found = false;

                    rip_lea_targets(code, site, |at, target| {
                        found |= at == site && targets.contains(&target);
                    });

                    found
                })
            },
        )
    }

    fn scan_leas(&self, targets: &[usize]) -> Vec<usize> {
        let leas = self.leas_by_target.get_or_init(|| self.index_leas());

        let mut sites: Vec<usize> = targets
            .iter()
            .flat_map(|&target| {
                let first = leas.partition_point(|&(lea_target, _)| lea_target < target);

                leas[first..]
                    .iter()
                    .take_while(move |&&(lea_target, _)| lea_target == target)
                    .map(|&(_, site)| site)
            })
            .collect();

        sites.sort_unstable();
        sites.dedup();

        sites
    }

    fn index_leas(&self) -> Vec<(usize, usize)> {
        let mut leas = Vec::new();

        for range in &self.executable {
            rip_lea_targets(Self::region(range), range.start, |site, target| {
                leas.push((target, site));
            });
        }

        leas.sort_unstable();

        leas
    }

    pub fn call_references(&self, slots: &[usize]) -> Vec<usize> {
        self.remembered(
            self.relative_all(slots).map(|slots| Query::Calls { slots }),
            || self.scan_calls(slots),
            |site| {
                self.code(site, INDIRECT_CALL_LEN).is_some_and(|code| {
                    code.starts_with(&INDIRECT_CALL) && {
                        let displacement = i32::from_le_bytes([code[2], code[3], code[4], code[5]]);
                        let slot =
                            (site + INDIRECT_CALL_LEN).wrapping_add_signed(displacement as isize);

                        slots.contains(&slot)
                    }
                })
            },
        )
    }

    pub fn direct_call_references(&self, target: usize) -> Vec<usize> {
        self.executable
            .iter()
            .flat_map(|range| {
                let code = Self::region(range);
                let searchable = &code[..code.len().saturating_sub(4)];

                memchr::memchr_iter(0xe8, searchable).filter_map(move |at| {
                    let displacement = i32::from_le_bytes(code[at + 1..at + 5].try_into().ok()?);
                    let site = range.start + at;
                    let reached = (site + 5).wrapping_add_signed(displacement as isize);

                    (reached == target).then_some(site)
                })
            })
            .collect()
    }

    fn scan_calls(&self, slots: &[usize]) -> Vec<usize> {
        let calls = self.calls_by_slot.get_or_init(|| self.index_calls());

        let mut sites: Vec<usize> = slots
            .iter()
            .flat_map(|&slot| {
                let first = calls.partition_point(|&(call_slot, _)| call_slot < slot);

                calls[first..]
                    .iter()
                    .take_while(move |&&(call_slot, _)| call_slot == slot)
                    .map(|&(_, site)| site)
            })
            .collect();

        sites.sort_unstable();
        sites.dedup();

        sites
    }

    fn index_calls(&self) -> Vec<(usize, usize)> {
        let mut calls = Vec::new();

        for range in &self.executable {
            rip_call_slots(Self::region(range), range.start, |site, slot| {
                calls.push((slot, site));
            });
        }

        calls.sort_unstable();

        calls
    }

    pub fn code(&self, address: usize, len: usize) -> Option<&'static [u8]> {
        Self::within(&self.executable, address, len)
    }

    pub fn code_before(&self, address: usize, at_most: usize) -> Option<(usize, &'static [u8])> {
        let range = self
            .executable
            .iter()
            .find(|range| range.contains(&address))?;
        let from = address.saturating_sub(at_most).max(range.start);

        Some((
            from,
            &Self::region(range)[from - range.start..address - range.start],
        ))
    }

    pub fn code_around(&self, address: usize, radius: usize) -> Option<(usize, &'static [u8])> {
        let range = self
            .executable
            .iter()
            .find(|range| range.contains(&address))?;
        let from = address.saturating_sub(radius).max(range.start);
        let to = address.saturating_add(radius).min(range.end);

        Some((
            from,
            &Self::region(range)[from - range.start..to - range.start],
        ))
    }

    pub fn is_code(&self, address: usize) -> bool {
        self.code(address, 1).is_some()
    }

    pub fn readable(&self, address: usize, len: usize) -> Option<&'static [u8]> {
        Self::within(&self.data, address, len).or_else(|| self.code(address, len))
    }

    fn within(ranges: &[Range<usize>], address: usize, len: usize) -> Option<&'static [u8]> {
        let range = ranges
            .iter()
            .find(|range| range.contains(&address) && address + len <= range.end)?;

        Some(&Self::region(range)[address - range.start..address - range.start + len])
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn executable_bytes(&self) -> usize {
        self.executable.iter().map(ExactSizeIterator::len).sum()
    }

    fn region(range: &Range<usize>) -> &'static [u8] {
        unsafe { std::slice::from_raw_parts(range.start as *const u8, range.len()) }
    }

    fn matches_code(&self, pattern: &Pattern, site: usize) -> bool {
        self.code(site, pattern.len())
            .is_some_and(|code| pattern.matches(code))
    }

    pub fn find_all(&self, pattern: &Pattern) -> Vec<usize> {
        self.remembered(
            Some(Query::Code {
                pattern: pattern.to_string(),
            }),
            || self.scan_all(pattern),
            |site| self.matches_code(pattern, site),
        )
    }

    fn scan_all(&self, pattern: &Pattern) -> Vec<usize> {
        self.executable
            .iter()
            .flat_map(|range| {
                pattern
                    .find_all(Self::region(range))
                    .into_iter()
                    .map(move |offset| range.start + offset)
            })
            .collect()
    }

    fn functions(&self) -> Option<Functions> {
        *self
            .functions
            .get_or_init(|| Functions::of(self, self.span.start))
    }

    pub fn function_at(&self, address: usize) -> Option<Range<usize>> {
        self.functions()?.containing(self, address)
    }

    pub fn functions_between(&self, range: Range<usize>) -> Vec<Range<usize>> {
        let Some(functions) = self.functions() else {
            return Vec::new();
        };
        let first = functions.first_after(range.start).saturating_sub(1);

        (first..functions.len())
            .map_while(|index| {
                functions
                    .get(self, index)
                    .filter(|function| function.start < range.end)
            })
            .filter(|function| range.start < function.end)
            .collect()
    }

    pub fn functions_holding(&self, sites: &[usize]) -> Vec<Range<usize>> {
        let mut functions: Vec<Range<usize>> = sites
            .iter()
            .filter_map(|&site| self.function_at(site))
            .collect();

        functions.sort_unstable_by_key(|function| function.start);
        functions.dedup();

        functions
    }

    pub fn function_code(&self, address: usize) -> Option<Vec<Instruction>> {
        let function = self.function_at(address)?;

        Some(decode_function(
            self.code(function.start, function.len())?,
            function.start,
        ))
    }

    pub fn shaped_in(&self, pattern: &Pattern, function: usize) -> Vec<Match> {
        let Some(shape) = Shape::of(pattern) else {
            return Vec::new();
        };

        self.function_code(function)
            .map(|code| shape.find_in(&code, true))
            .unwrap_or_default()
    }

    pub fn shaped_between(&self, pattern: &Pattern, range: Range<usize>) -> Vec<Match> {
        let Some(shape) = Shape::of(pattern) else {
            return Vec::new();
        };

        self.functions_between(range.clone())
            .into_iter()
            .filter_map(|function| {
                Some(decode_function(
                    self.code(function.start, function.len())?,
                    function.start,
                ))
            })
            .flat_map(|code| shape.find_in(&code, true))
            .filter(|found| range.contains(&found.at))
            .collect()
    }

    pub fn starts_shaped(&self, pattern: &Pattern, function: usize) -> bool {
        self.shaped_in(pattern, function)
            .iter()
            .any(|found| found.at == function)
    }

    pub fn find_shaped(&self, pattern: &Pattern) -> Vec<usize> {
        self.remembered(
            Some(Query::Shape {
                pattern: pattern.to_string(),
            }),
            || self.scan_shaped(pattern),
            |site| {
                self.shaped_in(pattern, site)
                    .iter()
                    .any(|found| found.at == site)
            },
        )
    }

    pub fn locate_shaped(&self, pattern: &Pattern) -> Located {
        match self.find_shaped(pattern)[..] {
            [] => Located::NotFound,
            [site] => Located::At(site),
            _ => Located::Ambiguous,
        }
    }

    fn scan_shaped(&self, pattern: &Pattern) -> Vec<usize> {
        let (Some(shape), Some(functions)) = (Shape::of(pattern), self.functions()) else {
            return Vec::new();
        };
        let turns = AtomicUsize::new(0);
        let workers = std::thread::available_parallelism().map_or(1, usize::from);

        let search = || {
            let mut found = Vec::new();

            loop {
                let first = turns.fetch_add(FUNCTIONS_A_TURN, Ordering::Relaxed);

                if first >= functions.len() {
                    return found;
                }

                let turn = first..(first + FUNCTIONS_A_TURN).min(functions.len());

                for function in turn.filter_map(|index| functions.get(self, index)) {
                    if let Some(code) = self.code(function.start, function.len()) {
                        let code = decode_function(code, function.start);

                        found.extend(shape.find_in(&code, true).into_iter().map(|one| one.at));
                    }
                }
            }
        };

        let mut sites: Vec<usize> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..workers).map(|_| scope.spawn(search)).collect();

            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap_or_default())
                .collect()
        });

        sites.sort_unstable();
        sites.dedup();

        sites
    }

    pub fn locate(&self, pattern: &Pattern) -> Located {
        let sites = self.remembered(
            Some(Query::Unique {
                pattern: pattern.to_string(),
            }),
            || self.scan_unique(pattern),
            |site| self.matches_code(pattern, site),
        );

        match sites[..] {
            [] => Located::NotFound,
            [site] => Located::At(site),
            _ => Located::Ambiguous,
        }
    }

    fn scan_unique(&self, pattern: &Pattern) -> Vec<usize> {
        let mut sites = Vec::new();

        for range in &self.executable {
            match pattern.find_unique(Self::region(range)) {
                FindResult::NotFound => {}
                FindResult::Unique(offset) => sites.push(range.start + offset),

                FindResult::Ambiguous { first, second } => {
                    sites.extend([range.start + first, range.start + second]);
                }
            }

            if sites.len() > 1 {
                sites.truncate(2);
                break;
            }
        }

        sites
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Located {
    At(usize),
    NotFound,
    NotInThisBuild,
    Ambiguous,
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAPS: &str = "\
55589eaa6000-5558abfcf000 r-xp 0a9f4000 00:25 287533385                  /opt/phoenix/bin/discord-phoenix
5558accfe000-5558acdca000 rw-p 18c4a000 00:25 287533385                  /opt/phoenix/bin/discord-phoenix
5558ac000000-5558ac100000 r--p 00000000 00:25 287533385                  /opt/phoenix/bin/discord-phoenix
7f2e3b01b000-7f2e3f82c000 r-xp 01b13000 00:25 287533398                  /opt/phoenix/lib/discord-phoenix/libdiscord_media_core.so
7ffff7fc1000-7ffff7fc5000 r--p 00000000 00:00 0                          [vvar]
";

    #[test]
    fn selects_only_the_named_executables_segments() {
        let segments = parse_maps(MAPS, "/opt/phoenix/bin/discord-phoenix");

        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].range, 0x55589eaa6000..0x5558abfcf000);
        assert!(segments[0].executable && !segments[0].writable);
        assert!(segments[1].writable && !segments[1].executable);
        assert!(!segments[2].executable && !segments[2].writable);
    }

    #[test]
    fn main_image_keeps_executable_ranges_only() {
        let image =
            MainImage::from_maps(PathBuf::from("/opt/phoenix/bin/discord-phoenix"), MAPS).unwrap();

        assert_eq!(image.executable, vec![0x55589eaa6000..0x5558abfcf000]);
        assert_eq!(image.executable_bytes(), 0x5558abfcf000 - 0x55589eaa6000);
    }

    #[test]
    fn missing_executable_mapping_is_an_error() {
        assert!(matches!(
            MainImage::from_maps(PathBuf::from("/opt/other"), MAPS),
            Err(ImageError::NoExecutableMapping { .. })
        ));
    }

    #[test]
    fn ignores_paths_with_spaces_belonging_to_other_files() {
        let maps = "55589eaa6000-5558abfcf000 r-xp 00000000 00:25 1  /opt/phoenix (deleted)/bin/discord-phoenix\n";

        assert!(parse_maps(maps, "/opt/phoenix/bin/discord-phoenix").is_empty());
    }

    #[test]
    fn finds_rip_relative_lea_targets() {
        let code = [
            0x90, 0x48, 0x8d, 0x35, 0x10, 0x00, 0x00, 0x00, 0x4c, 0x8d, 0x05, 0xf0, 0xff, 0xff,
            0xff, 0x48, 0x8d, 0x44, 0x24, 0x08,
        ];
        let mut found = Vec::new();

        rip_lea_targets(&code, 0x1000, |site, target| found.push((site, target)));

        assert_eq!(found, vec![(0x1001, 0x1018), (0x1008, 0x1000 + 15 - 0x10)]);
    }

    #[test]
    fn finds_calls_through_rip_relative_slots() {
        let code = [
            0x90, 0xff, 0x15, 0x10, 0x00, 0x00, 0x00, 0xff, 0x15, 0xf0, 0xff, 0xff, 0xff, 0xff,
            0xd0,
        ];
        let mut found = Vec::new();

        rip_call_slots(&code, 0x1000, |site, slot| found.push((site, slot)));

        assert_eq!(found, vec![(0x1001, 0x1017), (0x1007, 0x1000 + 13 - 0x10)]);
    }

    #[test]
    fn finds_direct_calls_to_one_function_in_executable_memory() {
        let code = Box::leak(Box::new([
            0x90_u8, 0xe8, 9, 0, 0, 0, 0x90, 0xe8, 3, 0, 0, 0, 0x90, 0x90, 0x90, 0xc3,
        ]));
        let base = code.as_ptr() as usize;
        let image = MainImage::from_segments(
            PathBuf::from("fixture"),
            &[Segment {
                range: base..base + code.len(),
                writable: false,
                executable: true,
            }],
        )
        .unwrap();

        assert_eq!(
            image.direct_call_references(base + 15),
            [base + 1, base + 7]
        );
        assert!(image.direct_call_references(base + 14).is_empty());
    }

    #[test]
    fn keeps_read_only_data_apart_from_code() {
        let image =
            MainImage::from_maps(PathBuf::from("/opt/phoenix/bin/discord-phoenix"), MAPS).unwrap();

        assert_eq!(image.data, vec![0x5558ac000000..0x5558ac100000]);
        assert!(!image.is_code(0x5558ac000000));
        assert!(image.is_code(0x55589eaa6000));
    }

    fn scratch_image(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("vibecord-image-{name}-{}", std::process::id()));

        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("image"), b"image").unwrap();

        directory
    }

    fn image_over(memory: &[u8], directory: &Path) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + memory.len() / 2;
        let image = directory.join("image");

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {path}\n{data:x}-{end:x} r--p 0 00:00 1  {path}\n",
            path = image.display(),
            end = code + memory.len(),
        );

        MainImage::from_maps(image, &maps)
            .unwrap()
            .remembering(directory.join("cache.json"))
    }

    fn lay_out(memory: &mut [u8], text_at: usize) -> (usize, usize) {
        const LEA_AT: usize = 0x40;
        const WORD_AT: usize = 0x30;

        let code = memory.as_ptr() as usize;
        let data = memory.len() / 2;

        let text = code + data + text_at;

        memory[data + text_at..data + text_at + 6].copy_from_slice(b"ANCHOR");
        memory[data + WORD_AT..data + WORD_AT + 8].copy_from_slice(&text.to_le_bytes());
        memory[LEA_AT..LEA_AT + 3].copy_from_slice(&[0x48, 0x8d, 0x05]);
        memory[LEA_AT + 3..LEA_AT + 7]
            .copy_from_slice(&(text.wrapping_sub(code + LEA_AT + 7) as i32).to_le_bytes());

        (text, code + LEA_AT)
    }

    #[test]
    fn finds_a_windows_source_path_from_its_canonical_anchor() {
        let directory = scratch_image("windows-source-path");
        let mut memory = vec![0_u8; 0x200];
        let path = b"src\\nav\\settings.rs";
        let at = memory.len() / 2 + 0x30;
        memory[at..at + path.len()].copy_from_slice(path);
        let image = image_over(&memory, &directory);

        assert_eq!(
            image.find_data(b"src/nav/settings.rs"),
            [memory.as_ptr() as usize + at]
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn finds_and_remembers_a_mixed_windows_source_path_from_its_canonical_anchor() {
        let directory = scratch_image("mixed-windows-source-path");
        let mut memory = vec![0_u8; 0x200];
        let path = b"async-task-4.8.0/src\\task.rs";
        let at = memory.len() / 2 + 0x30;
        let expected = memory.as_ptr() as usize + at;

        memory[at..at + path.len()].copy_from_slice(path);

        let first = image_over(&memory, &directory);
        assert_eq!(first.find_data(b"async-task-4.8.0/src/task.rs"), [expected]);
        first.save_memo().unwrap();

        let second = image_over(&memory, &directory);
        assert_eq!(
            second.find_data(b"async-task-4.8.0/src/task.rs"),
            [expected]
        );
        assert!(!second.memo.as_ref().unwrap().is_stale());

        fs::remove_dir_all(directory).unwrap();
    }

    fn ask(image: &MainImage) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
        let texts = image.find_data(b"ANCHOR");
        let words = texts
            .iter()
            .flat_map(|&text| image.words_within(text..text + 1))
            .collect();
        let leas = image.lea_references(&texts);

        (texts, words, leas)
    }

    #[test]
    fn a_second_launch_recalls_scans_without_redoing_them() {
        let directory = scratch_image("recall");
        let mut memory = vec![0_u8; 0x200];

        let (text, lea) = lay_out(&mut memory, 0x80);

        let first = image_over(&memory, &directory);
        let answers = ask(&first);

        assert_eq!(answers.0, [text]);
        assert_eq!(answers.2, [lea]);
        assert_eq!(answers.1.len(), 1);
        assert!(first.memo.as_ref().unwrap().is_stale());

        first.save_memo().unwrap();

        let second = image_over(&memory, &directory);

        assert_eq!(ask(&second), answers);
        assert!(!second.memo.as_ref().unwrap().is_stale());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn an_answer_the_image_contradicts_is_scanned_again() {
        let directory = scratch_image("contradicted");
        let mut memory = vec![0_u8; 0x200];

        lay_out(&mut memory, 0x80);

        let first = image_over(&memory, &directory);

        ask(&first);
        first.save_memo().unwrap();

        memory[0x100 + 0x80..0x100 + 0x86].fill(0);

        let (moved, lea) = lay_out(&mut memory, 0xa0);

        let second = image_over(&memory, &directory);
        let answers = ask(&second);

        assert_eq!(answers.0, [moved]);
        assert_eq!(answers.2, [lea]);
        assert!(second.memo.as_ref().unwrap().is_stale());

        fs::remove_dir_all(directory).unwrap();
    }
}
