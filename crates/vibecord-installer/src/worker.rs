use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

use tokio::{
    runtime::Runtime,
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        oneshot,
    },
    task::JoinHandle,
};
use vibecord_update::{Built, Commit, Pace, Progress, Report, UpdateError, Updater};

use crate::{
    error::{InstallerError, WorkerError, describe, describe_reason},
    installation,
    state::{Event, InstallEnd, Request},
};

#[derive(Clone)]
struct Outbox {
    events: Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Outbox {
    fn send(&self, event: Event) {
        if self.events.send(event).is_ok() {
            (self.wake)();
        }
    }
}

pub struct Worker {
    requests: Option<UnboundedSender<Request>>,
    events: Receiver<Event>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn spawn(
        updater: Updater,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, WorkerError> {
        let runtime = Runtime::new().map_err(WorkerError::Runtime)?;

        let (requests, incoming) = unbounded_channel();
        let (outgoing, events) = mpsc::channel();

        let outbox = Outbox {
            events: outgoing,
            wake: Arc::new(wake),
        };
        let thread = thread::Builder::new()
            .name("installer-worker".to_owned())
            .spawn(move || runtime.block_on(serve(updater, incoming, outbox)))
            .map_err(WorkerError::Thread)?;

        Ok(Self {
            requests: Some(requests),
            events,
            thread: Some(thread),
        })
    }

    pub fn request(&self, request: Request) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(request);
        }
    }

    pub fn next_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.requests = None;

        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn serve(updater: Updater, mut requests: UnboundedReceiver<Request>, outbox: Outbox) {
    let mut cancel: Option<oneshot::Sender<()>> = None;
    let mut change: Option<JoinHandle<()>> = None;

    while let Some(request) = requests.recv().await {
        let (updater, outbox) = (updater.clone(), outbox.clone());

        match request {
            Request::Inspect => {
                tokio::spawn(async move {
                    let found = installation::inspect(&updater).await;

                    if let Ok(installation) = &found {
                        let previous = updater.previous(installation.commit());

                        outbox.send(Event::Recalled(
                            previous.map_err(|error| describe_reason(&error)),
                        ));
                    }

                    outbox.send(Event::Inspected(found.map_err(|error| describe(&error))));
                });
            }

            Request::LookUp => {
                tokio::spawn(async move {
                    let found = updater.latest().await.map_err(InstallerError::from);

                    outbox.send(Event::LookedUp(found.map_err(|error| describe(&error))));
                });
            }

            Request::Install(commit) => {
                let (sender, cancelled) = oneshot::channel();

                cancel = Some(sender);
                change = Some(tokio::spawn(install(
                    updater,
                    Target::Newer(commit),
                    cancelled,
                    outbox,
                )));
            }

            Request::GoBack(commit) => {
                let (sender, cancelled) = oneshot::channel();

                cancel = Some(sender);
                change = Some(tokio::spawn(install(
                    updater,
                    Target::Back(commit),
                    cancelled,
                    outbox,
                )));
            }

            Request::Cancel => {
                if let Some(cancel) = cancel.take() {
                    let _ = cancel.send(());
                }
            }

            Request::Uninstall => {
                change = Some(tokio::spawn(async move {
                    let ended = installation::uninstall(&updater).await;

                    outbox.send(Event::UninstallEnded(
                        ended.map(drop).map_err(|error| describe(&error)),
                    ));
                }));
            }

            Request::Start => {
                tokio::spawn(async move {
                    let ended = installation::start(&updater).await;

                    outbox.send(Event::StartEnded(ended.map_err(|error| describe(&error))));
                });
            }
        }
    }

    drop(cancel);

    if let Some(change) = change {
        let _ = change.await;
    }
}

enum Target {
    Newer(Commit),
    Back(Commit),
}

async fn build(
    updater: &Updater,
    target: &Target,
    report: Report<'_>,
) -> Result<Built, UpdateError> {
    match target {
        Target::Newer(commit) => updater.build(commit, Pace::Full, report).await,

        Target::Back(commit) => {
            let left = updater.installed().await?;

            updater
                .build_back(commit, left.as_ref(), Pace::Full, report)
                .await
        }
    }
}

async fn build_and_install(
    updater: &Updater,
    target: &Target,
    cancelled: oneshot::Receiver<()>,
    report: Report<'_>,
) -> Result<InstallEnd, UpdateError> {
    let built = tokio::select! {
        biased;
        _ = cancelled => return Ok(InstallEnd::Cancelled),
        built = build(updater, target, report) => built?,
    };

    let _ = updater.install(&built, report).await?;
    Ok(InstallEnd::Installed)
}

async fn install(
    updater: Updater,
    target: Target,
    cancelled: oneshot::Receiver<()>,
    outbox: Outbox,
) {
    let report = |progress: Progress| outbox.send(Event::Progressed(progress));
    let ended = build_and_install(&updater, &target, cancelled, &report)
        .await
        .unwrap_or_else(|error| InstallEnd::Failed(describe(&InstallerError::from(error))));

    outbox.send(Event::InstallEnded(ended));
}
