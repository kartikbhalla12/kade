//! The connection to Jira and the issues that the panel lists.

use crate::{
    client::{Filter, IssueList, IssueQuery, JiraClient, Project, parse_site},
    criteria::Criteria,
};
use anyhow::{Context as _, Result};
use collections::HashMap;
use fs::Fs;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Subscription, Task,
    Window,
};
use project::project_settings::ProjectSettings;
use settings::{Settings as _, SettingsStore, update_settings_file};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use util::ResultExt as _;

const REFRESH_INTERVAL: Duration = Duration::from_secs(2 * 60);
const MAX_AGE_ON_ACTIVATION: Duration = Duration::from_secs(60);

#[derive(Clone, PartialEq)]
struct Login {
    email: SharedString,
    token: Arc<str>,
}

#[derive(Clone, PartialEq)]
enum SavedLogin {
    Reading,
    Missing,
    Found(Login),
    Failed(SharedString),
}

/// What the keychain holds for each site. All windows share it, because macOS can
/// ask for permission each time that the keychain is read.
#[derive(Default)]
struct SavedLogins {
    by_site: HashMap<SharedString, SavedLogin>,
}

struct GlobalSavedLogins(Entity<SavedLogins>);

impl Global for GlobalSavedLogins {}

impl SavedLogins {
    fn global(cx: &mut App) -> Entity<Self> {
        if let Some(logins) = cx.try_global::<GlobalSavedLogins>() {
            return logins.0.clone();
        }
        let logins = cx.new(|_| Self::default());
        cx.set_global(GlobalSavedLogins(logins.clone()));
        logins
    }

    fn get(&self, site: &SharedString) -> SavedLogin {
        self.by_site
            .get(site)
            .cloned()
            .unwrap_or(SavedLogin::Missing)
    }

    fn set(&mut self, site: SharedString, login: SavedLogin, cx: &mut Context<Self>) {
        self.by_site.insert(site, login);
        cx.notify();
    }

    /// Does nothing when the site was read before, unless that failed.
    fn read(&mut self, site: SharedString, cx: &mut Context<Self>) {
        if !matches!(self.by_site.get(&site), None | Some(SavedLogin::Failed(_))) {
            return;
        }
        self.set(site.clone(), SavedLogin::Reading, cx);
        let credentials = cx.read_credentials(&credentials_url(&site));
        cx.spawn(async move |this, cx| {
            let login = match credentials.await {
                Ok(None) => SavedLogin::Missing,
                Ok(Some((email, token))) => match String::from_utf8(token) {
                    Ok(token) => SavedLogin::Found(Login {
                        email: email.into(),
                        token: token.into(),
                    }),
                    Err(_) => SavedLogin::Failed("The saved token is not readable.".into()),
                },
                Err(error) => {
                    log::error!("Could not read the Jira token from the keychain: {error:#}");
                    SavedLogin::Failed(format!("{error:#}").into())
                }
            };
            this.update(cx, |this, cx| {
                // Someone may have connected or disconnected in the meantime.
                if this.get(&site) == SavedLogin::Reading {
                    this.set(site, login, cx);
                }
            })
            .ok();
        })
        .detach();
    }
}

/// Not the address itself, so that no other login for the site is touched.
fn credentials_url(site: &str) -> String {
    format!("kade-jira://{}", site.trim_start_matches("https://"))
}

fn configured_address(cx: &App) -> Option<&str> {
    ProjectSettings::get_global(cx).git.jira_url.as_deref()
}

fn configured_site(cx: &App) -> Option<SharedString> {
    parse_site(configured_address(cx)?).ok()
}

pub enum StoreEvent {
    Connected,
    Disconnected,
}

pub enum Connection {
    /// Reading the token from the keychain.
    Starting,
    /// `error` says why the saved token no longer works, or why connecting failed.
    Disconnected {
        error: Option<SharedString>,
    },
    Connecting,
    Connected(JiraClient),
}

/// Created by the panel and shared with the tabs that it opens.
pub struct JiraStore {
    connection: Connection,
    query: IssueQuery,
    issues: Option<IssueList>,
    criteria: Criteria,
    /// What Jira found for the criteria. Only loaded when `issues` is not the whole
    /// list, because otherwise the matching ones are all in there.
    narrowed_issues: Option<IssueList>,
    priorities: Vec<SharedString>,
    projects: Vec<Project>,
    filters: Vec<Filter>,
    projects_error: Option<SharedString>,
    filters_error: Option<SharedString>,
    refresh_error: Option<SharedString>,
    /// The site of the connection, or the one that connecting was last tried with.
    site: Option<SharedString>,
    /// The site in the settings, to notice when it is changed.
    configured_site: Option<SharedString>,
    login: Option<Login>,
    logins: Entity<SavedLogins>,
    /// The saved login that the connection was last updated for.
    seen_login: SavedLogin,
    /// Whether connecting failed before Jira could answer, so that it is worth trying
    /// again without being asked. Jira locks accounts that keep sending a wrong token.
    is_unreachable: bool,
    last_refresh: Option<Instant>,
    is_window_active: bool,
    is_panel_visible: bool,
    /// Dropping these cancels them, so a new connection or query never gets old results.
    connect_task: Option<Task<()>>,
    refresh_task: Option<Task<()>>,
    narrow_task: Option<Task<()>>,
    choices_task: Option<Task<()>>,
    _refresh_periodically: Task<()>,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<StoreEvent> for JiraStore {}

impl JiraStore {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let logins = SavedLogins::global(cx);
        let subscriptions = [
            cx.observe(&logins, |this, _, cx| this.follow_saved_login(cx)),
            cx.observe_global::<SettingsStore>(|this, cx| this.follow_settings(cx)),
            cx.observe_window_activation(window, |this, window, cx| {
                this.is_window_active = window.is_window_active();
                this.refresh_if_old(cx);
            }),
        ];
        let refresh_periodically = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                let updated = this.update(cx, |this, cx| {
                    if this.is_window_active && this.is_panel_visible {
                        this.refresh_in_background(cx);
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            connection: Connection::Disconnected { error: None },
            query: IssueQuery::Mine { project: None },
            issues: None,
            criteria: Criteria::default(),
            narrowed_issues: None,
            priorities: Vec::new(),
            projects: Vec::new(),
            filters: Vec::new(),
            projects_error: None,
            filters_error: None,
            refresh_error: None,
            site: None,
            configured_site: None,
            login: None,
            logins,
            seen_login: SavedLogin::Missing,
            is_unreachable: false,
            last_refresh: None,
            is_window_active: window.is_window_active(),
            is_panel_visible: false,
            connect_task: None,
            refresh_task: None,
            narrow_task: None,
            choices_task: None,
            _refresh_periodically: refresh_periodically,
            _subscriptions: subscriptions,
        };
        this.follow_settings(cx);
        this
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn client(&self) -> Option<&JiraClient> {
        match &self.connection {
            Connection::Connected(client) => Some(client),
            _ => None,
        }
    }

    /// The email address that was last connected with.
    pub fn email(&self) -> Option<&SharedString> {
        self.login.as_ref().map(|login| &login.email)
    }

    /// Whether there is a saved token that `refresh` tries again.
    pub fn can_retry(&self) -> bool {
        matches!(self.connection, Connection::Disconnected { .. })
            && matches!(
                self.seen_login,
                SavedLogin::Found(_) | SavedLogin::Failed(_)
            )
    }

    fn follow_settings(&mut self, cx: &mut Context<Self>) {
        let site = configured_site(cx);
        if site == self.configured_site {
            return;
        }
        self.configured_site = site.clone();
        // Connecting to another site saves its address in the settings.
        if site == self.site {
            return;
        }
        self.site = site.clone();
        self.login = None;
        if let Some(site) = site {
            self.logins.update(cx, |logins, cx| logins.read(site, cx));
        }
        self.apply_saved_login(cx);
    }

    /// The keychain was read, or another window connected or disconnected.
    fn follow_saved_login(&mut self, cx: &mut Context<Self>) {
        let saved = self.saved_login(cx);
        if saved == self.seen_login {
            return;
        }
        let is_in_use = self.client().is_some()
            && matches!(&saved, SavedLogin::Found(login) if Some(login) == self.login.as_ref());
        if is_in_use {
            self.seen_login = saved;
        } else {
            self.apply_saved_login(cx);
        }
    }

    fn saved_login(&self, cx: &App) -> SavedLogin {
        self.site
            .as_ref()
            .map_or(SavedLogin::Missing, |site| self.logins.read(cx).get(site))
    }

    fn apply_saved_login(&mut self, cx: &mut Context<Self>) {
        self.seen_login = self.saved_login(cx);
        match self.seen_login.clone() {
            SavedLogin::Reading => self.leave_connection(Connection::Starting, cx),
            SavedLogin::Missing => {
                self.leave_connection(Connection::Disconnected { error: None }, cx)
            }
            SavedLogin::Failed(error) => {
                let error = format!("The token could not be read from the keychain. {error}");
                self.leave_connection(
                    Connection::Disconnected {
                        error: Some(error.into()),
                    },
                    cx,
                );
            }
            SavedLogin::Found(login) => {
                if let Some(site) = self.site.clone() {
                    self.start_connecting(site, login, false, cx);
                }
            }
        }
    }

    /// Cancels everything that belongs to the current connection.
    fn leave_connection(&mut self, next: Connection, cx: &mut Context<Self>) {
        self.connect_task = None;
        self.refresh_task = None;
        self.narrow_task = None;
        self.choices_task = None;
        self.is_unreachable = false;
        self.issues = None;
        self.narrowed_issues = None;
        self.priorities.clear();
        self.projects.clear();
        self.filters.clear();
        self.projects_error = None;
        self.filters_error = None;
        self.refresh_error = None;
        self.last_refresh = None;
        let was_connected = self.client().is_some();
        self.connection = next;
        if was_connected {
            cx.emit(StoreEvent::Disconnected);
        }
        cx.notify();
    }

    pub fn connect(
        &mut self,
        address: String,
        email: String,
        token: String,
        cx: &mut Context<Self>,
    ) {
        let site = match parse_site(address.trim()) {
            Ok(site) => site,
            Err(error) => {
                self.leave_connection(
                    Connection::Disconnected {
                        error: Some(format!("{error:#}").into()),
                    },
                    cx,
                );
                return;
            }
        };
        let login = Login {
            email: email.trim().to_string().into(),
            token: token.trim().into(),
        };
        self.site = Some(site.clone());
        self.seen_login = self.saved_login(cx);
        self.start_connecting(site, login, true, cx);
    }

    fn start_connecting(
        &mut self,
        site: SharedString,
        login: Login,
        is_new: bool,
        cx: &mut Context<Self>,
    ) {
        self.leave_connection(Connection::Connecting, cx);
        self.login = Some(login.clone());
        let http_client = cx.http_client();
        self.connect_task = Some(cx.spawn(async move |this, cx| {
            let client = cx
                .background_spawn({
                    let site = site.clone();
                    let login = login.clone();
                    async move {
                        JiraClient::connect(http_client, site, &login.email, &login.token).await
                    }
                })
                .await;
            let client = match client {
                Ok(client) if is_new => {
                    let saved = cx.update(|cx| {
                        cx.write_credentials(
                            &credentials_url(&site),
                            &login.email,
                            login.token.as_bytes(),
                        )
                    });
                    saved
                        .await
                        .context("The token could not be saved in the keychain")
                        .map(|()| client)
                }
                client => client,
            };
            this.update(cx, |this, cx| {
                this.finish_connecting(client, site, login, is_new, cx)
            })
            .ok();
        }));
    }

    fn finish_connecting(
        &mut self,
        client: Result<JiraClient>,
        site: SharedString,
        login: Login,
        is_new: bool,
        cx: &mut Context<Self>,
    ) {
        self.connect_task = None;
        match client {
            Ok(client) => {
                self.connection = Connection::Connected(client);
                if is_new {
                    self.seen_login = SavedLogin::Found(login.clone());
                    self.logins.update(cx, |logins, cx| {
                        logins.set(site.clone(), SavedLogin::Found(login), cx)
                    });
                    save_address(site, cx);
                }
                cx.emit(StoreEvent::Connected);
                self.refresh(cx);
            }
            Err(error) => {
                log::error!("Could not connect to Jira: {error:#}");
                // Only failures of the network have another error as their cause.
                self.is_unreachable = !is_new && error.chain().len() > 1;
                self.connection = Connection::Disconnected {
                    error: Some(format!("{error:#}").into()),
                };
            }
        }
        cx.notify();
    }

    /// Forgets the token.
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        let Some(site) = self.site.clone() else {
            return;
        };
        self.leave_connection(Connection::Disconnected { error: None }, cx);
        self.seen_login = SavedLogin::Missing;
        self.logins.update(cx, |logins, cx| {
            logins.set(site.clone(), SavedLogin::Missing, cx)
        });
        let deleted = cx.delete_credentials(&credentials_url(&site));
        cx.spawn(async move |this, cx| {
            let Err(error) = deleted.await else {
                return;
            };
            log::error!("Could not remove the Jira token from the keychain: {error:#}");
            this.update(cx, |this, cx| {
                if this.site.as_ref() == Some(&site)
                    && let Connection::Disconnected { error: shown } = &mut this.connection
                {
                    let message =
                        format!("The token could not be removed from the keychain. {error:#}");
                    *shown = Some(message.into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn query(&self) -> &IssueQuery {
        &self.query
    }

    pub fn set_query(&mut self, query: IssueQuery, criteria: Criteria, cx: &mut Context<Self>) {
        let is_same_query = self.query == query;
        if is_same_query && self.criteria == criteria {
            return;
        }
        self.criteria = criteria;
        self.narrowed_issues = None;
        self.narrow_task = None;
        self.refresh_error = None;
        if is_same_query {
            self.load_narrowed_issues(cx);
        } else {
            self.query = query;
            self.issues = None;
            self.refresh_task = None;
            self.load_issues(cx);
        }
        cx.notify();
    }

    /// `None` until the current query was loaded once.
    pub fn issues(&self) -> Option<&IssueList> {
        self.issues.as_ref()
    }

    pub fn narrowed_issues(&self) -> Option<&IssueList> {
        self.narrowed_issues.as_ref()
    }

    /// The most important first. Empty until they are loaded, or when that failed.
    pub fn priorities(&self) -> &[SharedString] {
        &self.priorities
    }

    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    pub fn projects_error(&self) -> Option<&SharedString> {
        self.projects_error.as_ref()
    }

    pub fn filters(&self) -> &[Filter] {
        &self.filters
    }

    pub fn filters_error(&self) -> Option<&SharedString> {
        self.filters_error.as_ref()
    }

    pub fn is_loading_filters(&self) -> bool {
        self.choices_task.is_some()
    }

    /// Loads the issues, projects and filters, or tries to connect again. Starts over
    /// when a refresh is running, because that one can miss a change made since.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.client().is_some() {
            self.load_issues(cx);
            self.load_choices(cx);
        } else if self.can_retry() {
            if let (SavedLogin::Failed(_), Some(site)) = (&self.seen_login, self.site.clone()) {
                self.logins.update(cx, |logins, cx| logins.read(site, cx));
            }
            self.apply_saved_login(cx);
        }
    }

    pub fn is_refreshing(&self) -> bool {
        self.refresh_task.is_some() || self.narrow_task.is_some()
    }

    /// The last refresh failed. An older list may still be shown.
    pub fn refresh_error(&self) -> Option<&SharedString> {
        self.refresh_error.as_ref()
    }

    /// The list is only kept up to date while someone can see it.
    pub fn set_panel_visible(&mut self, is_visible: bool, cx: &mut Context<Self>) {
        self.is_panel_visible = is_visible;
        self.refresh_if_old(cx);
    }

    fn refresh_if_old(&mut self, cx: &mut Context<Self>) {
        let is_old = self
            .last_refresh
            .is_none_or(|time| time.elapsed() >= MAX_AGE_ON_ACTIVATION);
        if self.is_window_active && self.is_panel_visible && is_old {
            self.refresh_in_background(cx);
        }
    }

    fn refresh_in_background(&mut self, cx: &mut Context<Self>) {
        if self.client().is_some() {
            if self.refresh_task.is_none() {
                self.load_issues(cx);
            }
        } else if self.can_retry() && self.is_unreachable {
            self.apply_saved_login(cx);
        }
    }

    fn load_issues(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client().cloned() else {
            return;
        };
        let query = self.query.clone();
        self.last_refresh = Some(Instant::now());
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            let issues = cx
                .background_spawn(async move { client.list(&query, &Criteria::default()).await })
                .await;
            this.update(cx, |this, cx| this.finish_refresh(issues, cx))
                .ok();
        }));
        cx.notify();
    }

    fn finish_refresh(&mut self, issues: Result<IssueList>, cx: &mut Context<Self>) {
        self.refresh_task = None;
        self.refresh_error = None;
        match issues {
            Ok(issues) => {
                self.issues = Some(issues);
                self.load_narrowed_issues(cx);
            }
            Err(error) => {
                log::error!("Could not load the Jira issues: {error:#}");
                self.refresh_error = Some(format!("{error:#}").into());
            }
        }
        cx.notify();
    }

    fn load_narrowed_issues(&mut self, cx: &mut Context<Self>) {
        let has_more = self.issues.as_ref().is_some_and(|issues| issues.has_more);
        let client = self
            .client()
            .filter(|_| has_more && !self.criteria.is_empty() && self.query.can_be_narrowed())
            .cloned();
        let Some(client) = client else {
            self.narrowed_issues = None;
            self.narrow_task = None;
            return;
        };
        let query = self.query.clone();
        let criteria = self.criteria.clone();
        self.narrow_task = Some(cx.spawn(async move |this, cx| {
            let issues = cx
                .background_spawn(async move { client.list(&query, &criteria).await })
                .await;
            this.update(cx, |this, cx| {
                this.narrow_task = None;
                match issues {
                    Ok(issues) => this.narrowed_issues = Some(issues),
                    Err(error) => {
                        log::error!("Could not filter the Jira issues: {error:#}");
                        this.refresh_error = Some(format!("{error:#}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn load_choices(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client().cloned() else {
            return;
        };
        self.choices_task = Some(cx.spawn(async move |this, cx| {
            let (projects, filters, priorities) = cx
                .background_spawn(async move {
                    futures::join!(
                        client.projects(),
                        client.favorite_filters(),
                        client.priorities()
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.choices_task = None;
                this.projects_error = None;
                this.filters_error = None;
                if let Some(priorities) = priorities.log_err() {
                    this.priorities = priorities;
                }
                match projects {
                    Ok(projects) => this.projects = projects,
                    Err(error) => {
                        log::error!("Could not load the Jira projects: {error:#}");
                        this.projects_error = Some(format!("{error:#}").into());
                    }
                }
                match filters {
                    Ok(filters) => this.filters = filters,
                    Err(error) => {
                        log::error!("Could not load the Jira filters: {error:#}");
                        this.filters_error = Some(format!("{error:#}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

/// Issue keys in commits link to the address in the settings.
fn save_address(site: SharedString, cx: &App) {
    let is_saved =
        configured_address(cx).is_some_and(|address| address.trim_end_matches('/') == &*site);
    if !is_saved {
        update_settings_file(<dyn Fs>::global(cx), cx, move |settings, _| {
            settings.git.get_or_insert_default().jira_url = Some(site.to_string());
        });
    }
}
