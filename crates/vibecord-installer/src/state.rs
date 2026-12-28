use vibecord_update::{Commit, Progress, Release};

const KIBIBYTE: f64 = 1024.0;
const MEBIBYTE: f64 = 1024.0 * KIBIBYTE;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installation {
    Missing,
    Present(Option<Commit>),
}

impl Installation {
    pub fn commit(&self) -> Option<&Commit> {
        match self {
            Self::Missing => None,
            Self::Present(commit) => commit.as_ref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    Idle,
    Installing {
        progress: Option<Progress>,
        cancelling: bool,
    },
    Uninstalling,
    Starting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmation {
    Uninstall,
    TemporaryTrust,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Installed,
    WentBack,
    Cancelled,
    Uninstalled,
    Started,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primary {
    Install,
    Update,
    Reinstall,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Inspect,
    LookUp,
    Install(Commit),
    GoBack(Commit),
    Cancel,
    Uninstall,
    Start,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub retry: Request,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallEnd {
    Installed,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Refresh,
    InstallPressed,
    GoBackPressed,
    CancelPressed,
    UninstallPressed,
    StartPressed,
    Confirmed,
    Declined,
    RetryPressed,
    Dismissed,
    Inspected(Result<Installation, String>),
    Recalled(Result<Commit, String>),
    LookedUp(Result<Release, String>),
    Progressed(Progress),
    InstallEnded(InstallEnd),
    UninstallEnded(Result<(), String>),
    StartEnded(Result<(), String>),
}

#[derive(Clone, Debug)]
pub struct State {
    pub installation: Option<Installation>,
    pub newest: Option<Release>,
    pub previous: Option<Result<Commit, String>>,
    pub looking_up: bool,
    pub activity: Activity,
    pub confirmation: Option<Confirmation>,
    pub failure: Option<Failure>,
    pub notice: Option<Notice>,
    start_needs_consent: bool,
    installing: Option<Request>,
}

impl State {
    pub fn new(start_needs_consent: bool) -> Self {
        Self {
            installation: None,
            newest: None,
            previous: None,
            looking_up: false,
            activity: Activity::Idle,
            confirmation: None,
            failure: None,
            notice: None,
            start_needs_consent,
            installing: None,
        }
    }

    fn idle(&self) -> bool {
        self.activity == Activity::Idle
    }

    pub fn primary(&self) -> Primary {
        match &self.installation {
            None | Some(Installation::Missing) => Primary::Install,

            Some(Installation::Present(installed)) => {
                let newest = self.newest.as_ref().map(|release| &release.commit);

                if installed.as_ref().is_some() && installed.as_ref() == newest {
                    Primary::Reinstall
                } else {
                    Primary::Update
                }
            }
        }
    }

    pub fn can_install(&self) -> bool {
        self.idle() && self.installation.is_some() && self.newest.is_some() && !self.looking_up
    }

    pub fn is_installed(&self) -> bool {
        matches!(self.installation, Some(Installation::Present(_)))
    }

    pub fn can_use_installation(&self) -> bool {
        self.idle() && self.is_installed()
    }

    pub fn can_go_back(&self) -> bool {
        self.can_use_installation() && matches!(self.previous, Some(Ok(_)))
    }

    pub fn can_refresh(&self) -> bool {
        self.idle() && !self.looking_up
    }

    pub fn can_cancel(&self) -> bool {
        match &self.activity {
            Activity::Installing {
                progress,
                cancelling,
            } => !cancelling && *progress != Some(Progress::Installing),
            _ => false,
        }
    }

    fn clear_messages(&mut self) {
        self.failure = None;
        self.notice = None;
    }

    fn fail(&mut self, retry: Request, text: String) {
        self.failure = Some(Failure { retry, text });
    }

    fn refresh(&mut self) -> Vec<Request> {
        self.looking_up = true;
        vec![Request::Inspect, Request::LookUp]
    }

    fn install(&mut self, request: Request) -> Vec<Request> {
        self.clear_messages();
        self.installing = Some(request.clone());
        self.activity = Activity::Installing {
            progress: None,
            cancelling: false,
        };

        vec![request]
    }

    fn uninstall(&mut self) -> Vec<Request> {
        self.clear_messages();
        self.activity = Activity::Uninstalling;
        vec![Request::Uninstall]
    }

    fn start(&mut self) -> Vec<Request> {
        self.clear_messages();
        self.activity = Activity::Starting;
        vec![Request::Start]
    }

    fn retry(&mut self) -> Vec<Request> {
        if !self.idle() {
            return Vec::new();
        }

        let Some(failure) = self.failure.take() else {
            return Vec::new();
        };

        match failure.retry {
            Request::Inspect | Request::LookUp => self.refresh(),
            request @ (Request::Install(_) | Request::GoBack(_)) => self.install(request),
            Request::Uninstall => self.uninstall(),
            Request::Start => self.start(),
            Request::Cancel => Vec::new(),
        }
    }

    fn end_install(&mut self, end: InstallEnd) -> Vec<Request> {
        let request = self.installing.take();

        self.activity = Activity::Idle;

        match end {
            InstallEnd::Installed => {
                self.notice = Some(match request {
                    Some(Request::GoBack(_)) => Notice::WentBack,
                    _ => Notice::Installed,
                });
            }

            InstallEnd::Cancelled => self.notice = Some(Notice::Cancelled),

            InstallEnd::Failed(text) => {
                if let Some(request) = request {
                    self.fail(request, text);
                }
            }
        }

        vec![Request::Inspect]
    }

    fn end_action(
        &mut self,
        result: Result<(), String>,
        retry: Request,
        notice: Notice,
    ) -> Vec<Request> {
        self.activity = Activity::Idle;

        match result {
            Ok(()) => self.notice = Some(notice),
            Err(text) => self.fail(retry, text),
        }

        vec![Request::Inspect]
    }

    pub fn apply(&mut self, event: Event) -> Vec<Request> {
        match event {
            Event::Refresh if self.can_refresh() => {
                self.clear_messages();
                self.refresh()
            }

            Event::InstallPressed if self.can_install() => match &self.newest {
                Some(release) => {
                    let commit = release.commit.clone();

                    self.install(Request::Install(commit))
                }

                None => Vec::new(),
            },

            Event::GoBackPressed if self.can_go_back() => match &self.previous {
                Some(Ok(commit)) => {
                    let request = Request::GoBack(commit.clone());

                    self.install(request)
                }

                _ => Vec::new(),
            },

            Event::CancelPressed if self.can_cancel() => {
                if let Activity::Installing { cancelling, .. } = &mut self.activity {
                    *cancelling = true;
                }

                vec![Request::Cancel]
            }

            Event::UninstallPressed if self.can_use_installation() => {
                self.confirmation = Some(Confirmation::Uninstall);
                Vec::new()
            }

            Event::StartPressed if self.can_use_installation() => {
                if self.start_needs_consent {
                    self.confirmation = Some(Confirmation::TemporaryTrust);
                    Vec::new()
                } else {
                    self.start()
                }
            }

            Event::Confirmed => match self.confirmation.take() {
                Some(Confirmation::Uninstall) if self.can_use_installation() => self.uninstall(),
                Some(Confirmation::TemporaryTrust) if self.can_use_installation() => self.start(),
                _ => Vec::new(),
            },

            Event::Declined => {
                self.confirmation = None;
                Vec::new()
            }

            Event::RetryPressed => self.retry(),

            Event::Dismissed => {
                self.clear_messages();
                Vec::new()
            }

            Event::Inspected(Ok(installation)) => {
                self.installation = Some(installation);
                Vec::new()
            }

            Event::Recalled(previous) => {
                self.previous = Some(previous);
                Vec::new()
            }

            Event::Inspected(Err(text)) => {
                self.fail(Request::Inspect, text);
                Vec::new()
            }

            Event::LookedUp(result) => {
                self.looking_up = false;

                match result {
                    Ok(release) => self.newest = Some(release),
                    Err(text) => self.fail(Request::LookUp, text),
                }

                Vec::new()
            }

            Event::Progressed(step) => {
                if let Activity::Installing { progress, .. } = &mut self.activity {
                    *progress = Some(step);
                }

                Vec::new()
            }

            Event::InstallEnded(end) => self.end_install(end),

            Event::UninstallEnded(result) => {
                self.end_action(result, Request::Uninstall, Notice::Uninstalled)
            }

            Event::StartEnded(result) => self.end_action(result, Request::Start, Notice::Started),

            Event::Refresh
            | Event::InstallPressed
            | Event::GoBackPressed
            | Event::CancelPressed
            | Event::UninstallPressed
            | Event::StartPressed => Vec::new(),
        }
    }
}

pub fn size_text(bytes: u64) -> String {
    let bytes = bytes as f64;

    if bytes < MEBIBYTE {
        format!("{:.0} KiB", bytes / KIBIBYTE)
    } else {
        format!("{:.1} MiB", bytes / MEBIBYTE)
    }
}

pub fn step_text(progress: &Progress) -> String {
    match progress {
        Progress::Downloading {
            received,
            total: Some(total),
        } => format!(
            "Downloading: {} of {}",
            size_text(*received),
            size_text(*total)
        ),
        Progress::Downloading {
            received,
            total: None,
        } => format!("Downloading: {}", size_text(*received)),
        Progress::InstallingRust => "Installing Rust".to_owned(),

        Progress::Building { crates, current } => {
            format!("Compiling {current} ({crates} so far)")
        }

        Progress::Installing => "Installing".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(digit: char) -> Commit {
        Commit::parse(&digit.to_string().repeat(40)).unwrap()
    }

    fn release(digit: char) -> Release {
        Release {
            commit: commit(digit),
            summary: "Summary".to_owned(),
        }
    }

    fn ready(installation: Installation) -> State {
        let mut state = State::new(false);

        state.apply(Event::Refresh);
        state.apply(Event::Inspected(Ok(installation)));
        state.apply(Event::LookedUp(Ok(release('b'))));
        state
    }

    #[test]
    fn sizes_are_given_in_the_unit_that_fits() {
        assert_eq!(size_text(16 * 1024), "16 KiB");
        assert_eq!(size_text(3 * 1024 * 1024 / 2), "1.5 MiB");
    }

    #[test]
    fn the_first_refresh_inspects_and_looks_up_once() {
        let mut state = State::new(false);

        let requests = state.apply(Event::Refresh);

        assert_eq!(requests, [Request::Inspect, Request::LookUp]);
        assert!(!state.can_install());
        assert!(state.apply(Event::Refresh).is_empty());
    }

    #[test]
    fn the_button_fits_what_is_installed() {
        let label = |installation| ready(installation).primary();

        assert_eq!(label(Installation::Missing), Primary::Install);
        assert_eq!(
            label(Installation::Present(Some(commit('a')))),
            Primary::Update
        );
        assert_eq!(label(Installation::Present(None)), Primary::Update);
        assert_eq!(
            label(Installation::Present(Some(commit('b')))),
            Primary::Reinstall
        );
    }

    #[test]
    fn a_build_can_be_cancelled_until_it_is_installing() {
        let mut state = ready(Installation::Missing);

        let requests = state.apply(Event::InstallPressed);

        assert_eq!(requests, [Request::Install(commit('b'))]);
        assert!(state.can_cancel());
        assert!(state.apply(Event::InstallPressed).is_empty());

        assert_eq!(state.apply(Event::CancelPressed), [Request::Cancel]);
        assert!(!state.can_cancel());

        assert_eq!(
            state.apply(Event::InstallEnded(InstallEnd::Cancelled)),
            [Request::Inspect]
        );
        assert_eq!(state.notice, Some(Notice::Cancelled));

        state.apply(Event::InstallPressed);
        state.apply(Event::Progressed(Progress::Installing));

        assert!(state.apply(Event::CancelPressed).is_empty());
    }

    #[test]
    fn retrying_a_failed_install_builds_the_same_commit() {
        let mut state = ready(Installation::Missing);

        state.apply(Event::InstallPressed);
        state.apply(Event::InstallEnded(InstallEnd::Failed("broke".to_owned())));
        state.apply(Event::LookedUp(Ok(release('c'))));

        assert_eq!(state.failure.as_ref().unwrap().text, "broke");
        assert_eq!(
            state.apply(Event::RetryPressed),
            [Request::Install(commit('b'))]
        );
        assert_eq!(state.failure, None);
    }

    #[test]
    fn a_failed_lookup_keeps_the_installation_usable_and_can_be_retried() {
        let mut state = State::new(false);

        state.apply(Event::Refresh);
        state.apply(Event::Inspected(Ok(Installation::Present(Some(commit(
            'a',
        ))))));
        state.apply(Event::LookedUp(Err("offline".to_owned())));

        assert!(!state.can_install());
        assert!(state.can_use_installation());
        assert_eq!(
            state.apply(Event::RetryPressed),
            [Request::Inspect, Request::LookUp]
        );
    }

    #[test]
    fn going_back_is_offered_only_with_a_recorded_version_and_retries_itself() {
        let mut state = ready(Installation::Present(Some(commit('b'))));

        state.apply(Event::Recalled(Err("nothing recorded".to_owned())));

        assert!(!state.can_go_back());
        assert!(state.apply(Event::GoBackPressed).is_empty());

        state.apply(Event::Recalled(Ok(commit('a'))));

        assert_eq!(
            state.apply(Event::GoBackPressed),
            [Request::GoBack(commit('a'))]
        );
        assert!(state.can_cancel());

        state.apply(Event::InstallEnded(InstallEnd::Failed("broke".to_owned())));

        assert_eq!(
            state.apply(Event::RetryPressed),
            [Request::GoBack(commit('a'))]
        );

        state.apply(Event::InstallEnded(InstallEnd::Installed));

        assert_eq!(state.notice, Some(Notice::WentBack));
    }

    #[test]
    fn uninstalling_needs_confirmation() {
        let mut state = ready(Installation::Present(Some(commit('a'))));

        assert!(state.apply(Event::UninstallPressed).is_empty());

        state.apply(Event::Declined);

        assert!(state.apply(Event::Confirmed).is_empty());

        state.apply(Event::UninstallPressed);

        assert_eq!(state.apply(Event::Confirmed), [Request::Uninstall]);
        assert_eq!(state.activity, Activity::Uninstalling);

        state.apply(Event::UninstallEnded(Ok(())));

        assert_eq!(state.notice, Some(Notice::Uninstalled));
    }

    #[test]
    fn starting_asks_for_consent_only_where_it_is_needed() {
        let mut state = ready(Installation::Present(None));

        assert_eq!(state.apply(Event::StartPressed), [Request::Start]);

        let mut state = State::new(true);

        state.apply(Event::Inspected(Ok(Installation::Present(None))));

        assert!(state.apply(Event::StartPressed).is_empty());
        assert_eq!(state.confirmation, Some(Confirmation::TemporaryTrust));
        assert_eq!(state.apply(Event::Confirmed), [Request::Start]);
    }

    #[test]
    fn nothing_that_needs_an_installation_works_without_one() {
        let mut state = ready(Installation::Missing);

        assert!(state.apply(Event::StartPressed).is_empty());
        assert!(state.apply(Event::UninstallPressed).is_empty());
        assert_eq!(state.confirmation, None);
    }
}
