use crate::web_api::{LoginEnded, Pkce, WebApi, authorize_url};
use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use futures::{StreamExt as _, channel::mpsc::unbounded};
use gpui::{App, AppContext as _, Context, Entity, Global, SharedString, Task, TaskExt as _};
use oauth_callback_server::{OAuthCallbackServerConfig, start_oauth_callback_server_with_config};
use std::sync::Arc;
use util::ResultExt as _;

const CREDENTIALS_URL: &str = "kade-spotify://accounts.spotify.com";
const CLIENT_ID_KEY: &str = "spotify_client_id";
/// Has to be entered in the user's Spotify app. Spotify accepts any port for this address.
pub(crate) const REDIRECT_URI: &str = "http://127.0.0.1:8000/callback";

pub(crate) enum Login {
    /// The keychain wasn't read yet.
    Unknown,
    Reading,
    LoggedOut {
        error: Option<SharedString>,
    },
    WaitingForBrowser,
    LoggedIn(WebApi),
}

pub(crate) struct Account {
    login: Login,
    client_id: SharedString,
    login_task: Option<Task<()>>,
    save_task: Option<Task<()>>,
}

struct GlobalAccount(Entity<Account>);

impl Global for GlobalAccount {}

impl Account {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(account) = cx.try_global::<GlobalAccount>() {
            return account.0.clone();
        }
        let client_id = KeyValueStore::global(cx)
            .read_kvp(CLIENT_ID_KEY)
            .log_err()
            .flatten()
            .unwrap_or_default();
        let account = cx.new(|_| Self {
            login: Login::Unknown,
            client_id: client_id.into(),
            login_task: None,
            save_task: None,
        });
        cx.set_global(GlobalAccount(account.clone()));
        account
    }

    pub fn login(&self) -> &Login {
        &self.login
    }

    pub fn client_id(&self) -> &SharedString {
        &self.client_id
    }

    /// Waits until the player is opened, because macOS can ask for permission to read the
    /// keychain.
    pub fn read_saved_login(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.login, Login::Unknown) {
            return;
        }
        if self.client_id.is_empty() {
            self.set_login(Login::LoggedOut { error: None }, cx);
            return;
        }
        self.set_login(Login::Reading, cx);
        let credentials = cx.read_credentials(CREDENTIALS_URL);
        self.login_task = Some(cx.spawn(async move |this, cx| {
            let saved = credentials.await;
            this.update(cx, |this, cx| match saved {
                Ok(Some((client_id, refresh_token))) => match String::from_utf8(refresh_token) {
                    Ok(refresh_token) => {
                        this.client_id = client_id.into();
                        this.start_session(refresh_token, cx);
                    }
                    Err(_) => this.set_login(
                        Login::LoggedOut {
                            error: Some("The saved login could not be read".into()),
                        },
                        cx,
                    ),
                },
                Ok(None) => this.set_login(Login::LoggedOut { error: None }, cx),
                Err(error) => {
                    log::error!("Could not read the Spotify login from the keychain: {error:#}");
                    this.set_login(
                        Login::LoggedOut {
                            error: Some("The saved login could not be read".into()),
                        },
                        cx,
                    );
                }
            })
            .ok();
        }));
    }

    pub fn log_in(&mut self, client_id: &str, cx: &mut Context<Self>) {
        let client_id = client_id.trim().to_string();
        if client_id.is_empty() || !client_id.chars().all(|c| c.is_ascii_alphanumeric()) {
            self.set_login(
                Login::LoggedOut {
                    error: Some("Paste the Client ID of your Spotify app".into()),
                },
                cx,
            );
            return;
        }
        self.client_id = client_id.clone().into();
        self.set_login(Login::WaitingForBrowser, cx);

        let database = KeyValueStore::global(cx);
        let http_client = cx.http_client();
        self.login_task = Some(cx.spawn(async move |this, cx| {
            let result: Result<String> = async {
                database
                    .write_kvp(CLIENT_ID_KEY.to_string(), client_id.clone())
                    .await?;
                let (redirect_uri, callback) =
                    start_oauth_callback_server_with_config(OAuthCallbackServerConfig::default())?;
                let pkce = Pkce::generate();
                let url = authorize_url(&client_id, &redirect_uri, &pkce);
                cx.update(|cx| cx.open_url(&url));
                let answer = callback
                    .await
                    .context("The login took too long. Try again.")??;
                ensure!(
                    answer.state == pkce.state,
                    "The answer belongs to another login. Try again."
                );
                let refresh_token = cx
                    .background_spawn({
                        let client_id = client_id.clone();
                        async move {
                            WebApi::log_in(
                                &http_client,
                                &client_id,
                                &redirect_uri,
                                &answer.code,
                                &pkce.verifier,
                            )
                            .await
                        }
                    })
                    .await?;
                cx.update(|cx| {
                    cx.write_credentials(CREDENTIALS_URL, &client_id, refresh_token.as_bytes())
                })
                .await
                .context("The login could not be saved in the keychain")?;
                Ok(refresh_token)
            }
            .await;
            this.update(cx, |this, cx| match result {
                Ok(refresh_token) => {
                    this.start_session(refresh_token, cx);
                    cx.activate(true);
                }
                Err(error) => {
                    log::error!("Could not log in to Spotify: {error:#}");
                    this.set_login(
                        Login::LoggedOut {
                            error: Some(format!("{error:#}").into()),
                        },
                        cx,
                    );
                }
            })
            .ok();
        }));
    }

    pub fn cancel_login(&mut self, cx: &mut Context<Self>) {
        self.login_task = None;
        self.set_login(Login::LoggedOut { error: None }, cx);
    }

    pub fn log_out(&mut self, cx: &mut Context<Self>) {
        self.end_session(None, cx);
    }

    /// Logs out if `error` says that Spotify no longer accepts the login.
    pub fn handle_error(&mut self, error: &anyhow::Error, cx: &mut Context<Self>) {
        if error.is::<LoginEnded>() && matches!(self.login, Login::LoggedIn(_)) {
            self.end_session(Some(error.to_string().into()), cx);
        }
    }

    fn end_session(&mut self, error: Option<SharedString>, cx: &mut Context<Self>) {
        self.login_task = None;
        self.save_task = None;
        self.set_login(Login::LoggedOut { error }, cx);
        cx.delete_credentials(CREDENTIALS_URL)
            .detach_and_log_err(cx);
    }

    fn start_session(&mut self, refresh_token: String, cx: &mut Context<Self>) {
        let (sender, mut replaced_refresh_tokens) = unbounded::<String>();
        let client_id = Arc::<str>::from(self.client_id.as_ref());
        self.save_task = Some(cx.spawn({
            let client_id = client_id.clone();
            async move |_, cx| {
                while let Some(refresh_token) = replaced_refresh_tokens.next().await {
                    cx.update(|cx| {
                        cx.write_credentials(CREDENTIALS_URL, &client_id, refresh_token.as_bytes())
                    })
                    .await
                    .log_err();
                }
            }
        }));
        let api = WebApi::new(cx.http_client(), client_id, refresh_token, sender);
        self.set_login(Login::LoggedIn(api), cx);
    }

    fn set_login(&mut self, login: Login, cx: &mut Context<Self>) {
        self.login = login;
        cx.notify();
    }
}
