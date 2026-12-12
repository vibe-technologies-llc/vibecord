use std::{fs, io, ops::Range, path::PathBuf, sync::OnceLock};

use crate::scan::{FindResult, Pattern};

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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub range: Range<usize>,
    pub writable: bool,
    pub executable: bool,
}

impl Segment {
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

pub fn parse_maps(contents: &str, want_path: &str) -> Vec<Segment> {
    contents
        .lines()
        .filter_map(|line| Segment::parse(line, want_path))
        .collect()
}

#[derive(Clone, Debug)]
pub struct MainImage {
    path: PathBuf,
    executable: Vec<Range<usize>>,
    data: Vec<Range<usize>>,
    leas_by_target: OnceLock<Vec<(usize, usize)>>,
}

const LEA_LEN: usize = 7;
const LEA_OPCODE: u8 = 0x8d;
const RIP_RELATIVE_MODRM_MASK: u8 = 0xc7;
const RIP_RELATIVE_MODRM: u8 = 0x05;
const INDIRECT_CALL: [u8; 2] = [0xff, 0x15];
const INDIRECT_CALL_LEN: usize = 6;

fn is_wide_rex(byte: u8) -> bool {
    byte & 0xf8 == 0x48 && byte & 0x02 == 0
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
    pub fn current() -> Result<Self, ImageError> {
        let path = fs::read_link("/proc/self/exe").map_err(ImageError::Executable)?;
        let maps =
            fs::read_to_string("/proc/self/maps").map_err(|source| ImageError::ReadMaps {
                path: "/proc/self/maps",
                source,
            })?;

        Self::from_maps(path, &maps)
    }

    pub(crate) fn from_maps(path: PathBuf, maps: &str) -> Result<Self, ImageError> {
        let want = path.to_string_lossy();

        let segments = parse_maps(maps, &want);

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

        Ok(Self {
            path,
            executable,
            data,
            leas_by_target: OnceLock::new(),
        })
    }

    pub fn find_data(&self, needle: &[u8]) -> Vec<usize> {
        self.data
            .iter()
            .flat_map(|range| {
                memchr::memmem::find_iter(Self::region(range), needle)
                    .map(move |offset| range.start + offset)
            })
            .collect()
    }

    pub fn words_within(&self, values: Range<usize>) -> Vec<usize> {
        let word = size_of::<usize>();
        let (low, high) = (values.start, values.end);

        self.data
            .iter()
            .flat_map(|range| {
                let region = Self::region(range);
                let skip = range.start.next_multiple_of(word) - range.start;

                region
                    .get(skip..)
                    .unwrap_or_default()
                    .chunks_exact(word)
                    .enumerate()
                    .filter_map(move |(index, bytes)| {
                        let value = usize::from_le_bytes(bytes.try_into().ok()?);

                        (low..high)
                            .contains(&value)
                            .then_some(range.start + skip + index * word)
                    })
            })
            .collect()
    }

    pub fn lea_references(&self, targets: &[usize]) -> Vec<usize> {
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
        let mut sites = Vec::new();

        for range in &self.executable {
            rip_call_slots(Self::region(range), range.start, |site, slot| {
                if slots.contains(&slot) {
                    sites.push(site);
                }
            });
        }

        sites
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

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn executable_bytes(&self) -> usize {
        self.executable.iter().map(ExactSizeIterator::len).sum()
    }

    fn region(range: &Range<usize>) -> &'static [u8] {
        unsafe { std::slice::from_raw_parts(range.start as *const u8, range.len()) }
    }

    pub fn find_all(&self, pattern: &Pattern) -> Vec<usize> {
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

    pub fn locate(&self, pattern: &Pattern) -> Located {
        let mut unique: Option<usize> = None;

        for range in &self.executable {
            let region = Self::region(range);

            match pattern.find_unique(region) {
                FindResult::NotFound => {}
                FindResult::Ambiguous { .. } => return Located::Ambiguous,
                FindResult::Unique(offset) => {
                    if unique.is_some() {
                        return Located::Ambiguous;
                    }

                    unique = Some(range.start + offset);
                }
            }
        }

        unique.map_or(Located::NotFound, Located::At)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Located {
    At(usize),
    NotFound,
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
    fn keeps_read_only_data_apart_from_code() {
        let image =
            MainImage::from_maps(PathBuf::from("/opt/phoenix/bin/discord-phoenix"), MAPS).unwrap();

        assert_eq!(image.data, vec![0x5558ac000000..0x5558ac100000]);
        assert!(!image.is_code(0x5558ac000000));
        assert!(image.is_code(0x55589eaa6000));
    }
}
