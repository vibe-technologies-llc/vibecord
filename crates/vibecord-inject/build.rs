use std::{
    fs,
    hash::{DefaultHasher, Hasher},
    path::{Path, PathBuf},
};

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();

        if path.is_dir() {
            sources(&path, found);
        } else {
            found.push(path);
        }
    }
}

fn fingerprint(root: &Path, files: &[PathBuf]) -> u64 {
    let mut hasher = DefaultHasher::new();

    for file in files {
        hasher.write(
            file.strip_prefix(root)
                .unwrap_or(file)
                .as_os_str()
                .as_encoded_bytes(),
        );
        hasher.write(&fs::read(file).unwrap_or_default());
    }

    hasher.finish()
}

fn main() {
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let mut files = vec![root.join("Cargo.toml")];

    sources(&root.join("src"), &mut files);
    files.sort();

    let scans = [
        "src/functions.rs",
        "src/image.rs",
        "src/memo.rs",
        "src/scan.rs",
        "src/shape.rs",
    ]
    .map(|file| root.join(file));

    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!(
        "cargo:rustc-env=VIBECORD_INJECT_FINGERPRINT={:016x}",
        fingerprint(&root, &files)
    );
    println!(
        "cargo:rustc-env=VIBECORD_INJECT_SCANS={:016x}",
        fingerprint(&root, &scans)
    );
}
