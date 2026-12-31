#[used]
#[unsafe(no_mangle)]
pub static VIBECORD_INJECT_FINGERPRINT: &str = vibecord_inject::FINGERPRINT_TAG;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;
