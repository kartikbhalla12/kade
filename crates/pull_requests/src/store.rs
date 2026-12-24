//! The pull requests of the project's active repository.

use crate::github::{GitHubClient, PullRequestList, RepositoryName, parse_repository};
use collections::HashMap;
use git_ui::github_account::github_token;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription, Task, Window,
};
use project::{
    Project,
    git_store::{GitStore, GitStoreEvent, Repository},
};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2 * 60);
const MAX_AGE_ON_ACTIVATION: Duration = Duration::from_secs(60);

pub enum StoreEvent {
    /// The repository or the account changed, so open tabs keep their old client.
    ClientChanged,
}

pub enum StoreState {
    /// No folder with a git repository is open.
    NoRepository,
    /// The repository has no remote on github.com.
    NotOnGitHub,
    /// `gh` is missing or signed out. The message says what to do.
    SignedOut(SharedString),
    Loading,
    Ready(PullRequestList),
    /// Nothing could be loaded yet.
    Failed(SharedString),
}

/// Text that was typed in a tab and not sent before the tab was closed.
#[derive(Default)]
pub struct Drafts {
    pub comment: String,
    pub review: String,
}

#[derive(Clone, PartialEq)]
struct Target {
    directory: Arc<Path>,
    remote_url: String,
}

/// Created by the panel and shared with the tabs that it opens.
pub struct PullRequestStore {
    state: StoreState,
    client: Option<GitHubClient>,
    repository: Option<Entity<Repository>>,
    git_store: Entity<GitStore>,
    target: Option<Target>,
    /// The token of `client`, to notice when the account is switched.
    token: Option<Arc<str>>,
    /// Dropping it cancels the refresh, so a new target never gets old results.
    refresh_task: Option<Task<()>>,
    refresh_error: Option<SharedString>,
    last_refresh: Option<Instant>,
    drafts: HashMap<(RepositoryName, u64), Drafts>,
    is_window_active: bool,
    _refresh_periodically: Task<()>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<StoreEvent> for PullRequestStore {}

impl PullRequestStore {
    pub fn new(project: Entity<Project>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let git_store = project.read(cx).git_store().clone();
        let subscriptions = [
            cx.subscribe(&git_store, |this, _, event, cx| match event {
                GitStoreEvent::ActiveRepositoryChanged(_)
                | GitStoreEvent::RepositoryAdded
                | GitStoreEvent::RepositoryRemoved(_)
                | GitStoreEvent::RepositoryUpdated(_, _, true) => this.follow_repository(cx),
                _ => {}
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.is_window_active = window.is_window_active();
                let is_old = this
                    .last_refresh
                    .is_none_or(|time| time.elapsed() >= MAX_AGE_ON_ACTIVATION);
                if this.is_window_active && is_old {
                    this.refresh(cx);
                }
            }),
        ];
        let refresh_periodically = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                let updated = this.update(cx, |this, cx| {
                    if this.is_window_active {
                        this.refresh(cx);
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            state: StoreState::NoRepository,
            client: None,
            repository: None,
            git_store,
            target: None,
            token: None,
            refresh_task: None,
            refresh_error: None,
            drafts: HashMap::default(),
            last_refresh: None,
            is_window_active: window.is_window_active(),
            _refresh_periodically: refresh_periodically,
            _subscriptions: subscriptions,
        };
        this.follow_repository(cx);
        this
    }

    pub fn take_drafts(&mut self, repository: RepositoryName, number: u64) -> Drafts {
        self.drafts
            .remove(&(repository, number))
            .unwrap_or_default()
    }

    pub fn keep_drafts(&mut self, repository: RepositoryName, number: u64, drafts: Drafts) {
        if !drafts.comment.is_empty() || !drafts.review.is_empty() {
            self.drafts.insert((repository, number), drafts);
        }
    }

    pub fn state(&self) -> &StoreState {
        &self.state
    }

    pub fn client(&self) -> Option<&GitHubClient> {
        self.client.as_ref()
    }

    pub fn repository(&self) -> Option<&Entity<Repository>> {
        self.repository.as_ref()
    }

    pub fn is_refreshing(&self) -> bool {
        self.refresh_task.is_some()
    }

    /// The last refresh failed while an older list is still shown.
    pub fn refresh_error(&self) -> Option<&SharedString> {
        self.refresh_error.as_ref()
    }

    fn follow_repository(&mut self, cx: &mut Context<Self>) {
        self.repository = self.git_store.read(cx).active_repository();
        let target = self.repository.as_ref().and_then(|repository| {
            let repository = repository.read(cx);
            let remote_url = [
                &repository.remote_origin_url,
                &repository.remote_upstream_url,
            ]
            .into_iter()
            .flatten()
            .find(|url| parse_repository(url).is_some())?
            .clone();
            Some(Target {
                directory: repository.work_directory_abs_path.clone(),
                remote_url,
            })
        });

        if target.is_none() {
            // The remotes are not known before the first scan.
            let is_scanned = self
                .repository
                .as_ref()
                .is_some_and(|repository| repository.read(cx).scan_id > 0);
            self.state = match &self.repository {
                None => StoreState::NoRepository,
                Some(_) if is_scanned => StoreState::NotOnGitHub,
                Some(_) => StoreState::Loading,
            };
        }
        if target != self.target {
            self.refresh_task = None;
            self.refresh_error = None;
            self.last_refresh = None;
            self.token = None;
            if self.client.take().is_some() {
                cx.emit(StoreEvent::ClientChanged);
            }
            if target.is_some() {
                self.state = StoreState::Loading;
            }
            self.target = target;
            self.refresh(cx);
        }
        // The checked out branch may have changed, which the panel groups by.
        cx.notify();
    }

    /// Does nothing while a refresh is running.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        if self.refresh_task.is_some() {
            return;
        }
        if !matches!(self.state, StoreState::Ready(_)) {
            self.state = StoreState::Loading;
        }
        self.last_refresh = Some(Instant::now());
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            let token = cx
                .background_spawn({
                    let target = target.clone();
                    async move { github_token(&target.directory, &target.remote_url).await }
                })
                .await;
            let client = this.update(cx, |this, cx| match token {
                Ok(token) => this.client_for(token, &target, cx),
                Err(error) => {
                    this.finish_refresh(Err(error), StoreState::SignedOut, cx);
                    None
                }
            });
            let Ok(Some(client)) = client else {
                return;
            };
            let list = cx
                .background_spawn(async move { client.list_open().await })
                .await;
            this.update(cx, |this, cx| {
                this.finish_refresh(list, StoreState::Failed, cx)
            })
            .ok();
        }));
        cx.notify();
    }

    fn client_for(
        &mut self,
        token: Arc<str>,
        target: &Target,
        cx: &mut Context<Self>,
    ) -> Option<GitHubClient> {
        if self.client.is_none() || self.token.as_ref() != Some(&token) {
            let repository = parse_repository(&target.remote_url)?;
            self.client = Some(GitHubClient::new(
                cx.http_client(),
                token.clone(),
                repository,
            ));
            self.token = Some(token);
            cx.emit(StoreEvent::ClientChanged);
            cx.notify();
        }
        self.client.clone()
    }

    fn finish_refresh(
        &mut self,
        result: anyhow::Result<PullRequestList>,
        failed: fn(SharedString) -> StoreState,
        cx: &mut Context<Self>,
    ) {
        self.refresh_task = None;
        self.refresh_error = None;
        match result {
            Ok(list) => self.state = StoreState::Ready(list),
            Err(error) => {
                log::error!("Could not load the pull requests: {error:#}");
                let message = SharedString::from(format!("{error:#}"));
                if matches!(self.state, StoreState::Ready(_)) {
                    self.refresh_error = Some(message);
                } else {
                    self.state = failed(message);
                }
            }
        }
        cx.notify();
    }
}
