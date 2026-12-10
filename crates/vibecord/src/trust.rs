use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

const SYSTEM_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

const CERT_FILE_ENV: &str = "SSL_CERT_FILE";

#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error(
        "no system certificate bundle found; looked at ${CERT_FILE_ENV} and {SYSTEM_BUNDLES:?}"
    )]
    NoSystemBundle,
    #[error("reading the system certificate bundle {path} failed")]
    ReadSystemBundle {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("writing {path} failed")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

pub fn system_bundle() -> Result<PathBuf, TrustError> {
    env::var_os(CERT_FILE_ENV)
        .map(PathBuf::from)
        .into_iter()
        .chain(SYSTEM_BUNDLES.iter().map(PathBuf::from))
        .find(|path| path.is_file())
        .ok_or(TrustError::NoSystemBundle)
}

pub fn write_file(path: &Path, contents: &str) -> Result<(), TrustError> {
    let write_error = |source| TrustError::Write {
        path: path.to_owned(),
        source,
    };

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(write_error)?;
    }

    let staging = path.with_extension("tmp");

    fs::write(&staging, contents).map_err(write_error)?;
    fs::rename(&staging, path).map_err(write_error)
}

pub fn write_bundle(
    destination: &Path,
    system: &Path,
    authority_pem: &str,
) -> Result<(), TrustError> {
    let mut bundle = fs::read_to_string(system).map_err(|source| TrustError::ReadSystemBundle {
        path: system.to_owned(),
        source,
    })?;

    if !bundle.ends_with('\n') {
        bundle.push('\n');
    }

    bundle.push_str(authority_pem);

    write_file(destination, &bundle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_keeps_system_roots_and_appends_the_authority() {
        let directory = env::temp_dir().join(format!("vibecord-trust-{}", std::process::id()));
        let system = directory.join("system.pem");
        let bundle = directory.join("out/bundle.pem");

        fs::create_dir_all(&directory).unwrap();
        fs::write(
            &system,
            "-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----",
        )
        .unwrap();

        write_bundle(
            &bundle,
            &system,
            "-----BEGIN CERTIFICATE-----\nBBB\n-----END CERTIFICATE-----\n",
        )
        .unwrap();

        let written = fs::read_to_string(&bundle).unwrap();

        assert_eq!(written.matches("BEGIN CERTIFICATE").count(), 2);
        assert!(written.contains("-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nBBB"));

        fs::remove_dir_all(&directory).unwrap();
    }
}
