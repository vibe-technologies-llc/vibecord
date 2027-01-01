use std::{
    any::Any,
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
};

use iced_x86::{Decoder, DecoderOptions, Mnemonic};
use tracing::{error, info, warn};

use crate::{
    hook::{HookError, InlineHook},
    hooks::kits::{KitId, Kits},
    image::{Located, MainImage},
    parts,
    status::{HookReport, HookState},
};

const LONGEST_INSTRUCTION: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookName {
    BodyPhoenixDev,
    BodyPartyMode,
    OwnPage,
    SectionArms,
    GifPickerAnchor,
    OpenPlace,
    UploadTile,
    ReactionIds,
    ReactionPills,
    ReactionAvatars,
}

impl HookName {
    pub const fn id(self) -> &'static str {
        match self {
            Self::BodyPhoenixDev => "settings-body-phoenix-dev",
            Self::BodyPartyMode => "settings-body-party-mode",
            Self::OwnPage => "settings-own-page",
            Self::SectionArms => "settings-section-arms",
            Self::GifPickerAnchor => "gif-picker-anchor",
            Self::OpenPlace => "open-place",
            Self::UploadTile => "upload-tile",
            Self::ReactionIds => "reaction-pill-ids",
            Self::ReactionPills => "reaction-pill-views",
            Self::ReactionAvatars => "reaction-avatars",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Kit(KitId),
    Hook(HookName),
    AnyHook(&'static [HookName]),
}

impl Need {
    fn is_met(self, kits: &Kits, installed: &[HookName]) -> bool {
        match self {
            Self::Kit(kit) => kits.has(kit),
            Self::Hook(name) => installed.contains(&name),
            Self::AnyHook(names) => names.iter().any(|name| installed.contains(name)),
        }
    }
}

impl fmt::Display for Need {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kit(kit) => kit.fmt(formatter),
            Self::Hook(name) => formatter.write_str(name.id()),

            Self::AnyHook(names) => {
                let ids: Vec<&str> = names.iter().map(|name| name.id()).collect();

                formatter.write_str(&ids.join(" or "))
            }
        }
    }
}

#[derive(Default)]
pub struct Found(Option<Box<dyn Any>>);

impl Found {
    pub fn keep<T: 'static>(&mut self, value: T) {
        self.0 = Some(Box::new(value));
    }

    pub fn get<T: 'static>(&self) -> Option<&T> {
        self.0.as_ref()?.downcast_ref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    CallOrFunctionStart,
    AnyInstruction,
}

pub trait Hook: Send + Sync {
    fn id(&self) -> &'static str;

    fn summary(&self) -> &'static str;

    fn name(&self) -> Option<HookName> {
        None
    }

    fn requires(&self) -> &'static [Need] {
        &[]
    }

    fn landing(&self) -> Landing {
        Landing::CallOrFunctionStart
    }

    fn locate(&self, image: &MainImage, kits: &Kits, found: &mut Found) -> Located;

    unsafe fn install(
        &self,
        target: *mut u8,
        kits: &Kits,
        found: &Found,
    ) -> Result<InlineHook, HookError>;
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

fn is_inside_a_function(image: &MainImage, address: usize) -> bool {
    let Some(function) = image.function_at(address) else {
        return false;
    };

    let is_call = image
        .code(address, LONGEST_INSTRUCTION)
        .is_some_and(|code| {
            Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE)
                .decode()
                .mnemonic()
                == Mnemonic::Call
        });

    function.start != address && !is_call
}

fn starts_an_instruction(image: &MainImage, address: usize) -> bool {
    image.function_code(address).is_some_and(|code| {
        code.iter()
            .any(|instruction| instruction.ip() as usize == address)
    })
}

fn misplaced(image: &MainImage, address: usize, landing: Landing) -> Option<&'static str> {
    match landing {
        Landing::CallOrFunctionStart => is_inside_a_function(image, address)
            .then_some("is neither a call nor the start of a function"),

        Landing::AnyInstruction => {
            (!starts_an_instruction(image, address)).then_some("is not the start of an instruction")
        }
    }
}

fn waiting(needs: &[Need], kits: &Kits) -> String {
    let named: Vec<String> = needs
        .iter()
        .map(|need| match need {
            Need::Kit(kit) if kits.panicked(*kit) => format!("{kit} (its search panicked)"),
            other => other.to_string(),
        })
        .collect();

    format!("waits on {}", named.join(", "))
}

fn install_one(
    hook: &dyn Hook,
    image: &MainImage,
    kits: &Kits,
    installed: &[HookName],
) -> Option<(HookState, String, Option<InlineHook>)> {
    let unmet: Vec<Need> = hook
        .requires()
        .iter()
        .copied()
        .filter(|need| !need.is_met(kits, installed))
        .collect();

    if !unmet.is_empty() {
        let needs = unmet.iter().map(ToString::to_string).collect();

        return Some((HookState::Unmet { needs }, waiting(&unmet, kits), None));
    }

    let mut found = Found::default();

    Some(match hook.locate(image, kits, &mut found) {
        Located::NotInThisBuild => return None,
        Located::NotFound => (HookState::NotFound, "its target was not found".into(), None),
        Located::Ambiguous => (
            HookState::Ambiguous,
            "pattern matched more than one site".into(),
            None,
        ),

        Located::At(address) => {
            let target = address as *mut u8;

            if let Some(wrong) = misplaced(image, address, hook.landing()) {
                return Some((
                    HookState::VerifyFailed,
                    format!("{:#x} in the client {wrong}", image.offset_of(address)),
                    None,
                ));
            }

            match unsafe { hook.install(target, kits, &found) } {
                Ok(installed) => (
                    HookState::Installed,
                    format!("hooked at {:#x} in the client", image.offset_of(address)),
                    Some(installed),
                ),
                Err(error) => (HookState::Errored, format!("{error}"), None),
            }
        }
    })
}

pub fn install_all(image: &MainImage, kits: &Kits, hooks: &[Box<dyn Hook>]) -> Installed {
    let mut result = Installed::default();
    let mut names = Vec::new();
    let mut told = Vec::new();

    for hook in hooks {
        let id = hook.id();

        parts::take_lost();

        let outcome = catch_unwind(AssertUnwindSafe(|| {
            install_one(hook.as_ref(), image, kits, &names)
        }));

        let outcome = outcome.unwrap_or_else(|_| {
            error!(hook = id, "hook panicked while installing");
            Some((
                HookState::Panicked,
                "panicked while installing".into(),
                None,
            ))
        });
        let Some((state, detail, installed)) = outcome else {
            continue;
        };

        let mut missing = Vec::new();

        for need in hook.requires() {
            let Need::Kit(kit) = *need else {
                continue;
            };

            if !kits.has(kit) || !told.contains(&kit) {
                missing.extend(kits.lost(kit).cloned());
                told.push(kit);
            }
        }

        missing.extend(parts::take_lost());
        missing.dedup();

        if state.is_installed() {
            names.extend(hook.name());
        }

        match &state {
            HookState::Installed => info!(hook = id, %detail, ?missing, "hook installed"),
            other => warn!(hook = id, ?other, %detail, ?missing, "hook not installed"),
        }

        if let Some(installed) = installed {
            result.hooks.push(installed);
        }

        result.reports.push(HookReport {
            id: id.to_owned(),
            summary: hook.summary().to_owned(),
            state,
            detail,
            missing,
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
        requires: &'static [Need],
    }

    impl Hook for FakeHook {
        fn id(&self) -> &'static str {
            self.id
        }

        fn summary(&self) -> &'static str {
            "fake"
        }

        fn requires(&self) -> &'static [Need] {
            self.requires
        }

        fn locate(&self, _image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
            self.located
        }

        unsafe fn install(
            &self,
            _target: *mut u8,
            _kits: &Kits,
            _found: &Found,
        ) -> Result<InlineHook, HookError> {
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
                requires: &[],
            }),
            Box::new(FakeHook {
                id: "ambiguous",
                located: Located::Ambiguous,
                requires: &[],
            }),
            Box::new(FakeHook {
                id: "another build's",
                located: Located::NotInThisBuild,
                requires: &[],
            }),
        ];

        let installed = install_all(&image(), &Kits::default(), &hooks);

        assert_eq!(installed.count(), 0);
        assert_eq!(installed.reports.len(), 2);
        assert_eq!(installed.reports[0].state, HookState::NotFound);
        assert_eq!(installed.reports[1].state, HookState::Ambiguous);
    }

    #[test]
    fn only_a_call_or_a_function_start_is_ever_patched() {
        const PAGE: usize = 0x1000;
        const CALL_AT: usize = 0x20;

        let mut memory = vec![0x90_u8; PAGE * 2];

        let code = (memory.as_ptr() as usize).next_multiple_of(PAGE);
        let call = code - memory.as_ptr() as usize + CALL_AT;

        memory[call..call + 5].copy_from_slice(&[0xe8, 0, 0, 0, 0]);

        let maps = format!(
            "{code:x}-{:x} r-xp 0 00:00 1  /opt/phoenix/bin/discord-phoenix\n",
            code + PAGE
        );
        let image = MainImage::from_maps("/opt/phoenix/bin/discord-phoenix".into(), &maps)
            .unwrap()
            .with_functions(std::iter::once(code..code + PAGE).collect());

        let start = is_inside_a_function(&image, code);
        let call = is_inside_a_function(&image, code + CALL_AT);
        let middle = is_inside_a_function(&image, code + CALL_AT + 0x10);

        let between = misplaced(&image, code + CALL_AT + 0x10, Landing::AnyInstruction);
        let torn = misplaced(&image, code + CALL_AT + 1, Landing::AnyInstruction);

        assert!(!start);
        assert!(!call);
        assert!(middle);
        assert_eq!(between, None);
        assert!(torn.is_some());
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

            fn locate(&self, _image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
                panic!("boom")
            }

            unsafe fn install(
                &self,
                _target: *mut u8,
                _kits: &Kits,
                _found: &Found,
            ) -> Result<InlineHook, HookError> {
                unreachable!()
            }
        }

        let hooks: Vec<Box<dyn Hook>> = vec![Box::new(Panicky)];
        let installed = install_all(&image(), &Kits::default(), &hooks);

        assert_eq!(installed.reports[0].state, HookState::Panicked);
    }

    #[test]
    fn a_hook_whose_kit_or_companion_is_missing_waits_on_it_and_the_rest_go_on() {
        let hooks: Vec<Box<dyn Hook>> = vec![
            Box::new(FakeHook {
                id: "needs a kit",
                located: Located::At(0x1500),
                requires: &[Need::Kit(KitId::Markup)],
            }),
            Box::new(FakeHook {
                id: "needs a companion",
                located: Located::At(0x1500),
                requires: &[Need::Hook(HookName::OpenPlace)],
            }),
            Box::new(FakeHook {
                id: "independent",
                located: Located::NotFound,
                requires: &[],
            }),
        ];

        let kits = Kits::with_a_panicked_search(KitId::Markup);
        let installed = install_all(&image(), &kits, &hooks);
        let details: Vec<&str> = installed
            .reports
            .iter()
            .map(|report| report.detail.as_str())
            .collect();

        assert_eq!(
            installed.reports[1].state,
            HookState::Unmet {
                needs: vec!["open-place".into()]
            }
        );
        assert_eq!(
            details,
            [
                "waits on the text toolbar's markup (its search panicked)",
                "waits on open-place",
                "its target was not found",
            ]
        );
    }

    #[test]
    fn pattern_type_is_reachable_for_hook_authors() {
        assert!("48 8B".parse::<Pattern>().is_ok());
    }
}
