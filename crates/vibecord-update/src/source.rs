use std::{fs, path::Path};

use flate2::read::GzDecoder;
use tar::Archive;

use crate::{
    UpdateError,
    workspace::{file_error, remove_directory},
};

pub fn unpack(archive: &Path, unpacking: &Path, source: &Path) -> Result<(), UpdateError> {
    let packed = fs::File::open(archive).map_err(file_error(archive))?;

    remove_directory(unpacking)?;

    let mut contents = Archive::new(GzDecoder::new(packed));

    contents.set_preserve_mtime(false);
    contents
        .unpack(unpacking)
        .map_err(|source| UpdateError::Unpack {
            path: unpacking.to_owned(),
            source,
        })?;

    let folders: Vec<_> = fs::read_dir(unpacking)
        .map_err(file_error(unpacking))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();

    let [folder] = folders.as_slice() else {
        return Err(UpdateError::UnexpectedSource);
    };

    if !folder.join("Cargo.toml").is_file() {
        return Err(UpdateError::UnexpectedSource);
    }

    remove_directory(source)?;
    fs::rename(folder, source).map_err(file_error(source))?;
    remove_directory(unpacking)
}

#[cfg(test)]
mod tests {
    use std::{env, time::Duration};

    use flate2::{Compression, write::GzEncoder};
    use tar::{Builder, Header};

    use super::*;

    fn pack(path: &Path, files: &[&str]) {
        let mut builder = Builder::new(GzEncoder::new(
            fs::File::create(path).unwrap(),
            Compression::fast(),
        ));

        for file in files {
            let mut header = Header::new_gnu();

            header.set_size(2);
            header.set_mode(0o644);
            header.set_mtime(1);
            builder.append_data(&mut header, file, &b"hi"[..]).unwrap();
        }

        builder.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn the_one_folder_replaces_the_old_source_and_counts_as_new() {
        let root = env::temp_dir().join(format!("vibecord-unpack-{}", std::process::id()));
        let (archive, unpacking, source) =
            (root.join("a.tar.gz"), root.join("new"), root.join("source"));

        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("stale.rs"), "").unwrap();
        pack(&archive, &["repo-1/Cargo.toml", "repo-1/src/lib.rs"]);

        unpack(&archive, &unpacking, &source).unwrap();

        let age = fs::metadata(source.join("Cargo.toml"))
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap_or_default();

        assert!(source.join("src/lib.rs").is_file());
        assert!(!source.join("stale.rs").exists());
        assert!(age < Duration::from_secs(600));

        pack(&archive, &["one/Cargo.toml", "two/Cargo.toml"]);

        assert!(matches!(
            unpack(&archive, &unpacking, &source),
            Err(UpdateError::UnexpectedSource)
        ));
        assert!(source.join("Cargo.toml").is_file());

        fs::remove_dir_all(root).unwrap();
    }
}
