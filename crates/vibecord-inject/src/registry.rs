use std::panic::{AssertUnwindSafe, catch_unwind};

use tracing::{error, info, warn};

use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    status::{HookReport, HookState},
};

pub trait Hook: Send + Sync {
    fn id(&self) -> &'static str;

    fn summary(&self) -> &'static str;

    fn locate(&self, image: &MainImage) -> Located;

    fn verify(&self, _target: *const u8) -> bool {
        true
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError>;
}

#[derive(Default)]
pub struct Installed {
    hooks: Vec<InlineHook>,
    pub reports: Vec<HookReport>,
}

impl Installed {
    pub fn count(&self) -> usize {
        self.hooks.len()
    }
}

fn install_one(hook: &dyn Hook, image: &MainImage) -> (HookState, String, Option<InlineHook>) {
    match hook.locate(image) {
        Located::NotFound => (HookState::NotFound, "pattern matched no code".into(), None),
        Located::Ambiguous => (
            HookState::Ambiguous,
            "pattern matched more than one site".into(),
            None,
        ),

        Located::At(address) => {
            let target = address as *mut u8;

            if !hook.verify(target.cast_const()) {
                return (
                    HookState::VerifyFailed,
                    format!("verify rejected the site at {address:#x}"),
                    None,
                );
            }

            match unsafe { hook.install(target) } {
                Ok(installed) => (
                    HookState::Installed,
                    format!("hooked at {address:#x}"),
                    Some(installed),
                ),
                Err(error) => (HookState::Errored, format!("{error}"), None),
            }
        }
    }
}

pub fn install_all(image: &MainImage, hooks: &[Box<dyn Hook>]) -> Installed {
    let mut result = Installed::default();

    for hook in hooks {
        let id = hook.id();

        let outcome = catch_unwind(AssertUnwindSafe(|| install_one(hook.as_ref(), image)));

        let (state, detail, installed) = outcome.unwrap_or_else(|_| {
            error!(hook = id, "hook panicked while installing");
            (
                HookState::Panicked,
                "panicked while installing".into(),
                None,
            )
        });

        match &state {
            HookState::Installed => info!(hook = id, %detail, "hook installed"),
            other => warn!(hook = id, ?other, %detail, "hook not installed"),
        }

        if let Some(installed) = installed {
            result.hooks.push(installed);
        }

        result.reports.push(HookReport {
            id: id.to_owned(),
            summary: hook.summary().to_owned(),
            state,
            detail,
        });
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Pattern;

    struct FakeHook {
        id: &'static str,
        located: Located,
        verify: bool,
    }

    impl Hook for FakeHook {
        fn id(&self) -> &'static str {
            self.id
        }

        fn summary(&self) -> &'static str {
            "fake"
        }

        fn locate(&self, _image: &MainImage) -> Located {
            self.located
        }

        fn verify(&self, _target: *const u8) -> bool {
            self.verify
        }

        unsafe fn install(&self, _target: *mut u8) -> Result<InlineHook, HookError> {
            panic!("the test never reaches a real install")
        }
    }

    fn image() -> MainImage {
        let maps = "1000-2000 r-xp 0 00:00 1  /opt/phoenix/bin/discord-phoenix\n";
        MainImage::from_maps(
            std::path::PathBuf::from("/opt/phoenix/bin/discord-phoenix"),
            maps,
        )
        .unwrap()
    }

    #[test]
    fn records_a_report_for_every_hook_without_installing_missing_ones() {
        let hooks: Vec<Box<dyn Hook>> = vec![
            Box::new(FakeHook {
                id: "missing",
                located: Located::NotFound,
                verify: true,
            }),
            Box::new(FakeHook {
                id: "ambiguous",
                located: Located::Ambiguous,
                verify: true,
            }),
            Box::new(FakeHook {
                id: "rejected",
                located: Located::At(0x1500),
                verify: false,
            }),
        ];

        let installed = install_all(&image(), &hooks);

        assert_eq!(installed.count(), 0);
        assert_eq!(installed.reports.len(), 3);
        assert_eq!(installed.reports[0].state, HookState::NotFound);
        assert_eq!(installed.reports[1].state, HookState::Ambiguous);
        assert_eq!(installed.reports[2].state, HookState::VerifyFailed);
    }

    #[test]
    fn a_panicking_hook_is_isolated() {
        struct Panicky;

        impl Hook for Panicky {
            fn id(&self) -> &'static str {
                "panicky"
            }

            fn summary(&self) -> &'static str {
                "boom"
            }

            fn locate(&self, _image: &MainImage) -> Located {
                panic!("boom")
            }

            unsafe fn install(&self, _target: *mut u8) -> Result<InlineHook, HookError> {
                unreachable!()
            }
        }

        let hooks: Vec<Box<dyn Hook>> = vec![Box::new(Panicky)];
        let installed = install_all(&image(), &hooks);

        assert_eq!(installed.reports[0].state, HookState::Panicked);
    }

    #[test]
    fn pattern_type_is_reachable_for_hook_authors() {
        assert!("48 8B".parse::<Pattern>().is_ok());
    }
}
