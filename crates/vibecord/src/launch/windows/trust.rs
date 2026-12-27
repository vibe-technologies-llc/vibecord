use std::{io, ptr};

use tracing::error;
use windows_sys::{
    Win32::{
        Foundation::CRYPT_E_NOT_FOUND,
        Security::Cryptography::{
            CALG_SHA1, CERT_CONTEXT, CERT_FIND_SUBJECT_STR_W, CERT_STORE_ADD_NEW,
            CertAddEncodedCertificateToStore, CertCloseStore, CertDeleteCertificateFromStore,
            CertFindCertificateInStore, CertFreeCertificateContext, CertOpenSystemStoreW,
            CryptHashCertificate, HCERTSTORE, X509_ASN_ENCODING,
        },
    },
    core::w,
};

pub(super) fn thumbprint(der: &[u8]) -> io::Result<String> {
    let mut hash = [0; 20];

    let mut len = hash.len() as u32;
    let size = u32::try_from(der.len()).map_err(io::Error::other)?;

    let result = unsafe {
        CryptHashCertificate(
            0,
            CALG_SHA1,
            0,
            der.as_ptr(),
            size,
            hash.as_mut_ptr(),
            &mut len,
        )
    };

    if result == 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(hash.iter().map(|byte| format!("{byte:02X}")).collect())
}

pub(super) struct Store(HCERTSTORE);

impl Store {
    pub(super) fn current_user_roots() -> io::Result<Self> {
        let handle = unsafe { CertOpenSystemStoreW(0, w!("ROOT")) };

        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }

        Ok(Self(handle))
    }

    pub(super) fn vibecord_roots(&self) -> io::Result<Vec<String>> {
        let subject: Vec<_> = vibecord_proxy::AUTHORITY_NAME
            .encode_utf16()
            .chain([0])
            .collect();
        let mut found = Vec::new();
        let mut context = ptr::null_mut();

        loop {
            context = unsafe {
                CertFindCertificateInStore(
                    self.0,
                    X509_ASN_ENCODING,
                    0,
                    CERT_FIND_SUBJECT_STR_W,
                    subject.as_ptr().cast(),
                    context,
                )
            };

            if context.is_null() {
                let error = io::Error::last_os_error();

                return if error.raw_os_error() == Some(CRYPT_E_NOT_FOUND) {
                    Ok(found)
                } else {
                    Err(error)
                };
            }

            let der = unsafe {
                std::slice::from_raw_parts(
                    (*context).pbCertEncoded,
                    (*context).cbCertEncoded as usize,
                )
            };

            match thumbprint(der) {
                Ok(hash) => found.push(hash),

                Err(error) => {
                    unsafe { CertFreeCertificateContext(context) };
                    return Err(error);
                }
            }
        }
    }

    pub(super) fn add(&self, der: &[u8]) -> io::Result<TemporaryRoot<'_>> {
        let mut context = ptr::null_mut();
        let size = u32::try_from(der.len()).map_err(io::Error::other)?;

        let added = unsafe {
            CertAddEncodedCertificateToStore(
                self.0,
                X509_ASN_ENCODING,
                der.as_ptr(),
                size,
                CERT_STORE_ADD_NEW,
                &mut context,
            )
        };

        if added == 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(TemporaryRoot {
            _store: self,
            context,
        })
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        unsafe { CertCloseStore(self.0, 0) };
    }
}

pub(super) struct TemporaryRoot<'a> {
    _store: &'a Store,
    context: *mut CERT_CONTEXT,
}

impl TemporaryRoot<'_> {
    pub(super) fn remove(&mut self) -> io::Result<()> {
        let context = std::mem::replace(&mut self.context, ptr::null_mut());

        if !context.is_null() && unsafe { CertDeleteCertificateFromStore(context) } == 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(())
    }
}

impl Drop for TemporaryRoot<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.remove() {
            error!(%error, "could not remove the temporary vibecord certificate");
        }
    }
}

#[cfg(test)]
mod tests {
    use vibecord_proxy::CertificateAuthority;
    use windows_sys::Win32::Security::Cryptography::{
        CERT_STORE_CREATE_NEW_FLAG, CERT_STORE_PROV_MEMORY, CertEnumCertificatesInStore,
        CertOpenStore,
    };

    use super::*;

    fn count(store: &Store) -> usize {
        let mut context = ptr::null_mut();
        let mut count = 0;

        loop {
            context = unsafe { CertEnumCertificatesInStore(store.0, context) };

            if context.is_null() {
                return count;
            }

            count += 1;
        }
    }

    #[test]
    fn only_the_new_certificate_is_removed_on_success_or_early_return() {
        let handle = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_MEMORY,
                0,
                0,
                CERT_STORE_CREATE_NEW_FLAG,
                ptr::null(),
            )
        };

        assert!(!handle.is_null());

        let store = Store(handle);
        let ca = || CertificateAuthority::ephemeral(vec!["example.org".into()]).unwrap();
        let first = ca();
        let second = ca();

        let mut original = store.add(first.certificate_der()).unwrap();

        assert!(store.add(first.certificate_der()).is_err());
        assert_eq!(count(&store), 1);
        assert_eq!(
            store.vibecord_roots().unwrap(),
            [thumbprint(first.certificate_der()).unwrap()]
        );

        {
            let _temporary = store.add(second.certificate_der()).unwrap();

            assert_eq!(count(&store), 2);
        }

        assert_eq!(count(&store), 1);
        assert!(store.add(first.certificate_der()).is_err());

        original.remove().unwrap();

        assert_eq!(count(&store), 0);
        assert!(store.vibecord_roots().unwrap().is_empty());
    }
}
