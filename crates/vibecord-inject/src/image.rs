use std::{fs, io, ops::Range, path::PathBuf};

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

        let executable: Vec<Range<usize>> = parse_maps(maps, &want)
            .into_iter()
            .filter(|segment| segment.executable)
            .map(|segment| segment.range)
            .collect();

        if executable.is_empty() {
            return Err(ImageError::NoExecutableMapping { path });
        }

        Ok(Self { path, executable })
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
}
