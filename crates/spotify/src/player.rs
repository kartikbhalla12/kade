use crate::{
    PLAYS_WITHOUT_APP, PlaybackChange,
    account::{Account, Login},
    web_api::{DeviceGone, NoActiveDevice, Play, TooManyRequests, WebApi},
    web_player::{WebPlayer, WebPlayerEvent},
};
#[cfg(not(target_os = "windows"))]
use anyhow::Context as _;
use anyhow::Result;
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, Global, SharedString,
    Subscription, Task, WeakEntity,
};
use serde::Deserialize;
use settings::{Settings as _, SettingsStore};
use std::time::{Duration, Instant};
#[cfg(not(target_os = "windows"))]
use util::command::new_command;
use workspace::StatusBarSettings;

#[cfg(not(target_os = "windows"))]
const PLAYER_SCRIPT: &str = include_str!("player_script.js");
/// Spotify reports a change before it has finished it. Asking a Spotify that is about to quit
/// would also start it again.
const SETTLE_TIME: Duration = Duration::from_millis(400);
/// How long Spotify needs until it reports a change that it was asked for.
const CHANGE_DELAY: Duration = Duration::from_millis(700);
/// How often to ask what other devices play. Spotify only allows a number of requests that it
/// doesn't tell.
const WATCHED_INTERVAL: Duration = Duration::from_secs(10);
const PLAYING_INTERVAL: Duration = Duration::from_secs(30);
const PAUSE_AFTER_LIMIT: Duration = Duration::from_secs(60);
/// How long Spotify can still answer with the old shuffle state after it was changed.
const SHUFFLE_DELAY: Duration = Duration::from_secs(3);
const PLAYER_START_TIMEOUT: Duration = Duration::from_secs(15);
/// Spotify can need a moment until it knows a player that says it is ready.
const NEW_DEVICE_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(700), Duration::from_millis(1500)];
/// Moving within a song in the app is not reported. Asking the app costs no request to Spotify.
const WATCHED_APP_INTERVAL: Duration = Duration::from_secs(5);
/// How long Spotify can still say that an app that was closed is playing.
const CLOSE_DELAY: Duration = Duration::from_secs(3);
/// How long an app that was just opened needs until it can take over the music.
const TAKE_OVER_TIMEOUT: Duration = Duration::from_secs(20);
const TAKE_OVER_INTERVAL: Duration = Duration::from_secs(1);
/// What macOS answers when the user has not allowed Kade to control Spotify.
#[cfg(not(target_os = "windows"))]
const NOT_ALLOWED_ERROR: &str = "-1743";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    PlayPause,
    Next,
    Previous,
    /// Not a toggle, because Kade can know the state before Spotify reports it.
    SetShuffle(bool),
    Seek(Duration),
}

#[cfg(not(target_os = "windows"))]
impl Command {
    fn arguments(self) -> Vec<String> {
        let name = match self {
            Self::PlayPause => "play_pause",
            Self::Next => "next",
            Self::Previous => "previous",
            Self::SetShuffle(is_shuffling) => {
                return vec!["set_shuffle".into(), is_shuffling.to_string()];
            }
            Self::Seek(position) => {
                return vec!["seek".into(), position.as_secs_f64().to_string()];
            }
        };
        vec![name.into()]
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct Track {
    pub is_playing: bool,
    pub is_shuffling: bool,
    pub position_seconds: f64,
    pub duration_milliseconds: f64,
    pub uri: SharedString,
    pub name: SharedString,
    pub artist: SharedString,
    pub album: SharedString,
    pub cover_url: Option<SharedString>,
}

impl Track {
    pub fn duration(&self) -> Duration {
        Duration::try_from_secs_f64(self.duration_milliseconds / 1000.).unwrap_or_default()
    }

    fn is_same_song(&self, other: &Self) -> bool {
        self.name == other.name && self.album == other.album
    }

    fn position_after(&self, elapsed: Duration) -> Duration {
        let position = Duration::try_from_secs_f64(self.position_seconds).unwrap_or_default();
        let elapsed = if self.is_playing {
            elapsed
        } else {
            Duration::ZERO
        };
        position.saturating_add(elapsed).min(self.duration())
    }

    /// Songs from the user's own files have no cover.
    pub fn cover_url(&self) -> Option<SharedString> {
        self.cover_url
            .clone()
            .filter(|url| url.starts_with("https://"))
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) enum PlayerState {
    /// Spotify is closed, or has nothing to play.
    #[default]
    Hidden,
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    NotAllowed,
    Active {
        track: Track,
        measured_at: Instant,
    },
}

type AskApp = fn(Option<Command>, BackgroundExecutor) -> Task<Result<PlayerState>>;

pub(crate) struct Player {
    state: PlayerState,
    /// Then Kade only controls the app, and plays nothing itself.
    is_app_open: bool,
    /// The user does not allow Kade to control the app, so only the login is left.
    is_app_refused: bool,
    ask_app: AskApp,
    /// Moves the music from Kade to the app that was just opened.
    take_over_task: Option<Task<()>>,
    details_task: Option<Task<()>>,
    is_enabled: bool,
    is_app_installed: bool,
    /// Whether the player is open.
    is_watched: bool,
    account: Entity<Account>,
    /// Whether Spotify was used through the login the last time the account changed.
    had_api: bool,
    web_player: Option<WebPlayer>,
    web_player_task: Option<Task<()>>,
    /// The ID of Kade as a device, once its own player is ready.
    own_device: Option<SharedString>,
    /// Then the own player reports every change.
    plays_here: bool,
    error: Option<SharedString>,
    /// What the user chose, and when. Shown until Spotify reports the same.
    chosen_shuffle: Option<(bool, Instant)>,
    /// Spotify wants no requests until then.
    quiet_until: Option<Instant>,
    refresh_task: Option<Task<()>>,
    _change_task: Task<()>,
    _settings_subscription: Subscription,
    _account_subscription: Subscription,
}

struct GlobalPlayer(Entity<Player>);

impl Global for GlobalPlayer {}

impl Player {
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalPlayer>()
            .map(|player| player.0.clone())
    }

    pub fn set_global(
        mut changes: futures::channel::mpsc::UnboundedReceiver<PlaybackChange>,
        cx: &mut App,
    ) {
        let account = Account::global(cx);
        if PLAYS_WITHOUT_APP {
            account.update(cx, |account, cx| account.read_saved_login(cx));
        }
        let player = cx.new(|cx: &mut Context<Self>| {
            let mut this = Self {
                state: PlayerState::Hidden,
                is_app_open: false,
                is_app_refused: false,
                ask_app,
                take_over_task: None,
                details_task: None,
                is_enabled: StatusBarSettings::get_global(cx).spotify_button,
                is_app_installed: true,
                is_watched: false,
                had_api: false,
                web_player: None,
                web_player_task: None,
                own_device: None,
                plays_here: false,
                error: None,
                chosen_shuffle: None,
                quiet_until: None,
                _account_subscription: cx.observe(&account, |this, _, cx| this.account_changed(cx)),
                account,
                refresh_task: None,
                _change_task: cx.spawn(async move |this, cx| {
                    while let Some(change) = changes.next().await {
                        if this
                            .update(cx, |this, cx| this.app_changed(change, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                }),
                _settings_subscription: cx.observe_global::<SettingsStore>(|this, cx| {
                    let is_enabled = StatusBarSettings::get_global(cx).spotify_button;
                    if this.is_enabled != is_enabled {
                        this.is_enabled = is_enabled;
                        this.refresh(Duration::ZERO, cx);
                    }
                }),
            };
            this.refresh(Duration::ZERO, cx);
            this
        });
        cx.set_global(GlobalPlayer(player));
    }

    pub fn state(&self) -> &PlayerState {
        &self.state
    }

    pub fn position(&self) -> Option<Duration> {
        match &self.state {
            PlayerState::Active { track, measured_at } => {
                Some(track.position_after(measured_at.elapsed()))
            }
            PlayerState::Hidden | PlayerState::NotAllowed => None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.is_enabled
    }

    pub fn is_app_installed(&self) -> bool {
        self.is_app_installed
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// With this, everything goes through the login, and the Spotify app isn't needed.
    fn api(&self, cx: &App) -> Option<WebApi> {
        if !PLAYS_WITHOUT_APP {
            return None;
        }
        let account = self.account.read(cx);
        match account.login() {
            Login::LoggedIn(api) if !account.needs_premium() => Some(api.clone()),
            _ => None,
        }
    }

    /// Otherwise everything goes through the login.
    fn uses_app(&self, cx: &App) -> bool {
        self.api(cx).is_none() || self.is_app_open && !self.is_app_refused
    }

    fn app_changed(&mut self, change: PlaybackChange, cx: &mut Context<Self>) {
        match change {
            PlaybackChange::Opened => self.app_opened(cx),
            PlaybackChange::Closed => self.app_closed(cx),
            // Asking the app now could start it again.
            PlaybackChange::Stopped if self.api(cx).is_none() => {
                self.refresh_task = None;
                self.set_state(PlayerState::Hidden, cx);
            }
            // The app may be about to quit, which is reported as well.
            PlaybackChange::Stopped => self.refresh(CHANGE_DELAY, cx),
            PlaybackChange::Changed => self.refresh(SETTLE_TIME, cx),
        }
    }

    fn app_opened(&mut self, cx: &mut Context<Self>) {
        if self.is_app_open || self.take_over_task.is_some() {
            return;
        }
        let is_playing =
            matches!(&self.state, PlayerState::Active { track, .. } if track.is_playing);
        match self.api(cx) {
            Some(api) if self.plays_here && is_playing => self.move_to_app(api, cx),
            _ => self.control_app(cx),
        }
    }

    /// From now on, the app is the only player.
    fn control_app(&mut self, cx: &mut Context<Self>) {
        self.take_over_task = None;
        self.is_app_open = true;
        self.is_app_refused = false;
        self.error = None;
        self.stop_web_player();
        self.refresh(SETTLE_TIME, cx);
    }

    /// Kade plays until the app is ready, which then goes on at the same place.
    fn move_to_app(&mut self, api: WebApi, cx: &mut Context<Self>) {
        let own_device = self.own_device.clone();
        self.take_over_task = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let started_at = executor.now();
            while executor.now().duration_since(started_at) < TAKE_OVER_TIMEOUT {
                let moved = cx
                    .background_spawn({
                        let (api, own_device) = (api.clone(), own_device.clone());
                        async move { api.move_to_other_computer(own_device.as_deref()).await }
                    })
                    .await;
                match moved {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(error) => {
                        log::warn!("The Spotify app could not take over the music: {error:#}")
                    }
                }
                executor.timer(TAKE_OVER_INTERVAL).await;
                // The user pressed play in the app, or paused Kade.
                let is_needed = this
                    .read_with(cx, |this, _| {
                        this.plays_here
                            && matches!(&this.state, PlayerState::Active { track, .. } if track.is_playing)
                    })
                    .unwrap_or(false);
                if !is_needed {
                    break;
                }
            }
            this.update(cx, |this, cx| this.control_app(cx)).ok();
        }));
    }

    fn app_closed(&mut self, cx: &mut Context<Self>) {
        let was_moving = self.take_over_task.take().is_some();
        if !self.is_app_open {
            if was_moving {
                self.refresh(CHANGE_DELAY, cx);
            }
            return;
        }
        self.is_app_open = false;
        self.refresh_task = None;
        self.details_task = None;
        if self.api(cx).is_none() {
            self.set_state(PlayerState::Hidden, cx);
            return;
        }
        // Closing the app means silence. The song stays, so that Kade can go on with it.
        let position = self.position();
        if let PlayerState::Active { track, measured_at } = &mut self.state {
            track.position_seconds = position.unwrap_or_default().as_secs_f64();
            track.is_playing = false;
            *measured_at = Instant::now();
        }
        cx.notify();
        if self.is_watched {
            self.start_web_player(cx);
        }
        self.refresh(CLOSE_DELAY, cx);
    }

    fn account_changed(&mut self, cx: &mut Context<Self>) {
        let has_api = self.api(cx).is_some();
        if self.had_api == has_api {
            return;
        }
        self.had_api = has_api;
        self.error = None;
        self.quiet_until = None;
        if !has_api {
            self.stop_web_player();
        } else if self.is_watched {
            self.start_web_player(cx);
        }
        self.set_state(PlayerState::Hidden, cx);
        self.refresh(Duration::ZERO, cx);
    }

    pub fn set_watched(&mut self, is_watched: bool, cx: &mut Context<Self>) {
        self.is_watched = is_watched;
        if !is_watched {
            return;
        }
        self.error = None;
        self.start_web_player(cx);
        #[cfg(target_os = "macos")]
        {
            self.is_app_installed = crate::playback_changes::is_installed();
        }
        #[cfg(target_os = "windows")]
        cx.spawn(async move |this, cx| {
            let is_installed = cx
                .background_spawn(async { crate::app_windows::is_installed() })
                .await;
            this.update(cx, |this, cx| {
                this.is_app_installed = is_installed;
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.refresh(Duration::ZERO, cx);
    }

    fn start_web_player(&mut self, cx: &mut Context<Self>) {
        if self.web_player.is_some()
            || self.is_app_open
            || !self.is_enabled
            || self.api(cx).is_none()
        {
            return;
        }
        match WebPlayer::start() {
            Ok((web_player, mut events)) => {
                self.web_player = Some(web_player);
                self.web_player_task = Some(cx.spawn(async move |this, cx| {
                    while let Some(event) = events.next().await {
                        if this
                            .update(cx, |this, cx| this.handle_web_player(event, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
            }
            Err(error) => self.web_player_failed(&format!("{error:#}"), cx),
        }
    }

    fn stop_web_player(&mut self) {
        self.web_player = None;
        self.web_player_task = None;
        self.own_device = None;
        self.plays_here = false;
    }

    /// Spotify forgets the player while the computer sleeps, and the player doesn't always notice.
    fn restart_web_player(&mut self, cx: &mut Context<Self>) {
        self.stop_web_player();
        self.start_web_player(cx);
    }

    /// Other devices still work without it.
    fn web_player_failed(&mut self, error: &str, cx: &mut Context<Self>) {
        log::error!("The Spotify player failed: {error}");
        let was_playing = self.plays_here;
        self.stop_web_player();
        self.error = Some("Kade can't play music itself right now".into());
        if was_playing {
            self.refresh(CHANGE_DELAY, cx);
        }
        cx.notify();
    }

    fn handle_web_player(&mut self, event: WebPlayerEvent, cx: &mut Context<Self>) {
        match event {
            WebPlayerEvent::TokenNeeded => {
                let Some(api) = self.api(cx) else {
                    return;
                };
                cx.spawn(async move |this, cx| {
                    let token = cx
                        .background_spawn(async move { api.access_token(None).await })
                        .await;
                    this.update(cx, |this, cx| match token {
                        Ok(token) => {
                            if let Some(web_player) = &this.web_player {
                                web_player.set_token(&token);
                            }
                        }
                        Err(error) => {
                            this.account
                                .update(cx, |account, cx| account.handle_error(&error, cx));
                            this.web_player_failed(&format!("{error:#}"), cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
            WebPlayerEvent::Ready(device) => {
                self.own_device = Some(device);
                cx.notify();
            }
            WebPlayerEvent::NotReady => self.own_device = None,
            WebPlayerEvent::State(Some(track)) => {
                self.plays_here = true;
                self.refresh_task = None;
                self.set_state(
                    PlayerState::Active {
                        track,
                        measured_at: Instant::now(),
                    },
                    cx,
                );
            }
            WebPlayerEvent::State(None) => {
                if self.plays_here {
                    self.plays_here = false;
                    self.refresh(CHANGE_DELAY, cx);
                }
            }
            WebPlayerEvent::AccountError(_) => self
                .account
                .update(cx, |account, cx| account.set_needs_premium(cx)),
            WebPlayerEvent::AuthenticationError(error) if is_missing_permission(&error) => {
                self.web_player_failed(&error, cx);
                self.error =
                    Some("To play music in Kade, log out of Spotify here and log in again".into());
            }
            WebPlayerEvent::InitializationError(error)
            | WebPlayerEvent::AuthenticationError(error) => self.web_player_failed(&error, cx),
            WebPlayerEvent::PlaybackError(error) => {
                log::error!("Spotify could not play a song: {error}");
                self.error = Some("Spotify could not play this song".into());
                cx.notify();
            }
        }
    }

    /// Plays on the device that is active, or else in Kade.
    pub fn play(&mut self, play: Play, api: WebApi, cx: &mut Context<Self>) -> Task<Result<()>> {
        let executor = cx.background_executor().clone();
        if !PLAYS_WITHOUT_APP {
            return cx.background_spawn(async move {
                match &play {
                    Play::On(device) => api.move_to(device, &executor).await,
                    _ => api.play(&play).await,
                }
            });
        }
        self.error = None;
        if self.is_app_open {
            return cx.background_spawn(async move {
                match &play {
                    Play::On(device) => api.move_to(device, &executor).await,
                    _ => api.play(&play).await,
                }
            });
        }
        self.start_web_player(cx);
        cx.spawn(async move |this, cx| {
            let play = std::sync::Arc::new(play);
            let played = cx
                .background_spawn({
                    let (api, play) = (api.clone(), play.clone());
                    async move {
                        match &*play {
                            Play::On(device) => api.move_to(device, &executor).await,
                            _ => api.play_on(&play, None).await,
                        }
                    }
                })
                .await;
            match played {
                Err(error) if error.is::<NoActiveDevice>() => {}
                // The active device can be Kade's own player from before the computer slept.
                Err(error) if error.is::<DeviceGone>() && !matches!(&*play, Play::On(_)) => {}
                played => return played,
            }
            let play_on = |device: SharedString, cx: &mut AsyncApp| {
                let (api, play) = (api.clone(), play.clone());
                cx.background_spawn(async move { api.play_on(&play, Some(&device)).await })
            };
            if let Some(device) = wait_for_own_device(&this, cx).await {
                match play_on(device, cx).await {
                    Err(error) if error.is::<DeviceGone>() => {
                        log::warn!("Spotify has forgotten Kade's player, starting it again");
                        this.update(cx, |this, cx| this.restart_web_player(cx))?;
                    }
                    played => return played,
                }
            } else {
                this.update(cx, |this, cx| {
                    if this.web_player.is_some() {
                        log::warn!("Kade's Spotify player is not ready, starting it again");
                        this.restart_web_player(cx);
                    }
                })?;
            }
            let Some(device) = wait_for_own_device(&this, cx).await else {
                return cx
                    .background_spawn(async move { api.play(&play).await })
                    .await;
            };
            for delay in NEW_DEVICE_RETRY_DELAYS {
                match play_on(device.clone(), cx).await {
                    Err(error) if error.is::<DeviceGone>() => {}
                    played => return played,
                }
                cx.background_executor().timer(delay).await;
            }
            play_on(device, cx).await
        })
    }

    pub fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        if let Command::SetShuffle(is_shuffling) = command {
            self.chosen_shuffle = Some((is_shuffling, Instant::now()));
            self.set_state(self.state.clone(), cx);
        }
        if let Some(api) = self.api(cx).filter(|_| !self.uses_app(cx)) {
            self.run_with_api(command, api, cx);
            return;
        }
        let answer = (self.ask_app)(Some(command), cx.background_executor().clone());
        // Not in `refresh_task`, where a change of song would cancel it.
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                this.apply(result, cx);
                if matches!(command, Command::SetShuffle(_)) {
                    // Shows the truth in case Spotify has refused it.
                    this.refresh(SHUFFLE_DELAY, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn run_with_api(&mut self, command: Command, api: WebApi, cx: &mut Context<Self>) {
        self.error = None;
        let track = match &self.state {
            PlayerState::Active { track, .. } => Some(track.clone()),
            PlayerState::Hidden | PlayerState::NotAllowed => None,
        };
        if self.plays_here
            && let Some(web_player) = &self.web_player
        {
            match command {
                Command::PlayPause => return web_player.run("togglePlay", None),
                Command::Next => return web_player.run("nextTrack", None),
                Command::Previous => return web_player.run("previousTrack", None),
                Command::Seek(position) => {
                    let position = position.as_secs_f64() * 1000.;
                    return web_player.run("seek", Some(position.into()));
                }
                // Spotify's player has no function for this.
                Command::SetShuffle(_) => {}
            }
        }
        let was_shuffling = !matches!(command, Command::SetShuffle(true));
        let task = match (command, track) {
            (_, Some(track)) if command != Command::PlayPause || track.is_playing => {
                cx.background_spawn(async move { api.control(command, &track).await })
            }
            (Command::PlayPause, _) => self.play(Play::Resume, api, cx),
            _ => return,
        };
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    log::error!("Spotify request failed: {error:#}");
                    this.error = Some(error.to_string().into());
                    if matches!(command, Command::SetShuffle(_)) {
                        this.chosen_shuffle = None;
                        if let PlayerState::Active { track, .. } = &mut this.state {
                            track.is_shuffling = was_shuffling;
                        }
                    }
                    this.account
                        .update(cx, |account, cx| account.handle_error(&error, cx));
                    cx.notify();
                }
                this.refresh(CHANGE_DELAY, cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn seek(&mut self, position: Duration, cx: &mut Context<Self>) {
        let PlayerState::Active { track, measured_at } = &mut self.state else {
            return;
        };
        track.position_seconds = position.min(track.duration()).as_secs_f64();
        *measured_at = Instant::now();
        cx.notify();
        if let Some(api) = self.api(cx).filter(|_| !self.uses_app(cx)) {
            self.run_with_api(Command::Seek(position), api, cx);
            return;
        }
        let command = Command::Seek(position);
        let answer = (self.ask_app)(Some(command), cx.background_executor().clone());
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| match result {
                // The answer can still have the old position.
                Ok(PlayerState::Active { .. }) => this.refresh(SETTLE_TIME, cx),
                result => this.apply(result, cx),
            })
            .ok();
        })
        .detach();
    }

    pub fn refresh(&mut self, delay: Duration, cx: &mut Context<Self>) {
        if !self.is_enabled {
            self.refresh_task = None;
            self.stop_web_player();
            self.set_state(PlayerState::Hidden, cx);
            return;
        }
        if self.plays_here {
            return;
        }
        let Some(api) = self.api(cx).filter(|_| !self.uses_app(cx)) else {
            let ask_app = self.ask_app;
            self.refresh_task = Some(cx.spawn(async move |this, cx| {
                let executor = cx.background_executor().clone();
                executor.timer(delay).await;
                let result = ask_app(None, executor).await;
                this.update(cx, |this, cx| {
                    this.apply(result, cx);
                    if this.is_watched && this.is_app_open {
                        this.refresh(WATCHED_APP_INTERVAL, cx);
                    }
                })
                .ok();
            }));
            return;
        };
        let quiet = self
            .quiet_until
            .map(|until| until.saturating_duration_since(Instant::now()))
            .unwrap_or_default();
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay.max(quiet)).await;
            let playback = cx
                .background_spawn(async move { api.playback().await })
                .await;
            this.update(cx, |this, cx| this.apply_playback(playback, cx))
                .ok();
        }));
    }

    fn apply_playback(&mut self, playback: Result<Option<Track>>, cx: &mut Context<Self>) {
        if self.plays_here || self.uses_app(cx) {
            return;
        }
        match playback {
            // Nothing plays anywhere. Kade can still go on with the last song.
            Ok(None) => {
                if let PlayerState::Active { track, .. } = &mut self.state {
                    track.is_playing = false;
                    cx.notify();
                }
            }
            Ok(track) => {
                let state = track.map_or(PlayerState::Hidden, |track| PlayerState::Active {
                    track,
                    measured_at: Instant::now(),
                });
                self.set_state(state, cx);
            }
            Err(error) => {
                log::error!("Could not ask Spotify what is playing: {error:#}");
                self.wait_after_limit(&error);
                self.account
                    .update(cx, |account, cx| account.handle_error(&error, cx));
                if self.api(cx).is_none() {
                    return;
                }
            }
        }
        let remaining = match &self.state {
            PlayerState::Active { track, .. } if track.is_playing => Some(
                track
                    .duration()
                    .saturating_sub(self.position().unwrap_or_default()),
            ),
            _ => None,
        };
        if let Some(delay) = time_until_next_look(self.is_watched, remaining) {
            self.refresh(delay, cx);
        }
    }

    fn apply(&mut self, result: Result<PlayerState>, cx: &mut Context<Self>) {
        // The login can have ended the need for the app while it was asked, or the app was closed.
        if !self.uses_app(cx) {
            return;
        }
        match result {
            Ok(PlayerState::NotAllowed) if self.api(cx).is_some() => {
                self.is_app_refused = true;
                self.refresh(Duration::ZERO, cx);
            }
            Ok(mut state) => {
                self.keep_details(&mut state);
                self.set_state(state, cx);
                self.load_details(cx);
            }
            Err(error) => {
                log::error!("Spotify did not answer: {error:#}");
                self.set_state(PlayerState::Hidden, cx);
            }
        }
    }

    /// Windows knows neither the address of a song nor its cover, so they come from the login.
    fn keep_details(&self, state: &mut PlayerState) {
        if let (PlayerState::Active { track, .. }, PlayerState::Active { track: known, .. }) =
            (state, &self.state)
            && track.uri.is_empty()
            && track.is_same_song(known)
        {
            track.uri = known.uri.clone();
            track.cover_url = known.cover_url.clone();
        }
    }

    fn load_details(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api(cx) else {
            return;
        };
        let song = match &self.state {
            PlayerState::Active { track, .. } if track.uri.is_empty() => track.clone(),
            _ => {
                self.details_task = None;
                return;
            }
        };
        if self.quiet_until.is_some_and(|until| until > Instant::now()) {
            return;
        }
        self.details_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHANGE_DELAY).await;
            let playback = cx
                .background_spawn(async move { api.playback().await })
                .await;
            this.update(cx, |this, cx| match playback {
                Ok(Some(details)) if details.is_same_song(&song) => {
                    if let PlayerState::Active { track, .. } = &mut this.state
                        && track.is_same_song(&details)
                    {
                        track.uri = details.uri;
                        track.cover_url = details.cover_url;
                        cx.notify();
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    log::warn!("Could not ask Spotify about the song: {error:#}");
                    this.wait_after_limit(&error);
                }
            })
            .ok();
        }));
    }

    fn wait_after_limit(&mut self, error: &anyhow::Error) {
        if let Some(limit) = error.downcast_ref::<TooManyRequests>() {
            let pause = limit.retry_after.unwrap_or_default().max(PAUSE_AFTER_LIMIT);
            self.quiet_until = Some(Instant::now() + pause);
        }
    }

    fn set_state(&mut self, mut state: PlayerState, cx: &mut Context<Self>) {
        if let PlayerState::Active { track, .. } = &mut state {
            keep_chosen_shuffle(track, &mut self.chosen_shuffle);
        }
        self.state = state;
        cx.notify();
    }
}

/// Logins from before Kade could play music don't allow it. Spotify calls that "Invalid token
/// scopes".
fn is_missing_permission(error: &str) -> bool {
    error.to_ascii_lowercase().contains("scope")
}

/// An answer that is older than the user's choice must not undo it.
fn keep_chosen_shuffle(track: &mut Track, chosen: &mut Option<(bool, Instant)>) {
    let Some((is_shuffling, chosen_at)) = *chosen else {
        return;
    };
    if chosen_at.elapsed() < SHUFFLE_DELAY {
        track.is_shuffling = is_shuffling;
    } else {
        *chosen = None;
    }
}

async fn wait_for_own_device(
    player: &WeakEntity<Player>,
    cx: &mut AsyncApp,
) -> Option<SharedString> {
    let started_at = Instant::now();
    while started_at.elapsed() < PLAYER_START_TIMEOUT {
        let (device, is_starting) = player
            .read_with(cx, |player, _| {
                (player.own_device.clone(), player.web_player.is_some())
            })
            .ok()?;
        if device.is_some() || !is_starting {
            return device;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    None
}

/// `remaining` is the rest of the song, if one is playing. Without one, nothing changes by itself.
fn time_until_next_look(is_watched: bool, remaining: Option<Duration>) -> Option<Duration> {
    let interval = if is_watched {
        WATCHED_INTERVAL
    } else {
        remaining.map(|_| PLAYING_INTERVAL)?
    };
    let song_end = remaining.map(|remaining| remaining + Duration::from_secs(1));
    Some(song_end.map_or(interval, |song_end| song_end.min(interval)))
}

#[cfg(target_os = "windows")]
fn ask_app(command: Option<Command>, executor: BackgroundExecutor) -> Task<Result<PlayerState>> {
    executor.spawn(async move { crate::app_windows::ask(command) })
}

#[cfg(not(target_os = "windows"))]
fn ask_app(command: Option<Command>, executor: BackgroundExecutor) -> Task<Result<PlayerState>> {
    executor.spawn(run_script(command))
}

#[cfg(not(target_os = "windows"))]
async fn run_script(command: Option<Command>) -> Result<PlayerState> {
    let output = new_command("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", PLAYER_SCRIPT])
        .args(command.map(Command::arguments).unwrap_or_default())
        .output()
        .await
        .context("failed to run osascript")?;
    parse_output(
        output.status.success(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

#[cfg(not(target_os = "windows"))]
fn parse_output(succeeded: bool, output: &str, error: &str) -> Result<PlayerState> {
    if !succeeded {
        if error.contains(NOT_ALLOWED_ERROR) {
            return Ok(PlayerState::NotAllowed);
        }
        anyhow::bail!("{}", error.trim());
    }
    let track = serde_json::from_str::<Option<Track>>(output.trim())
        .context("the answer could not be read")?;
    Ok(match track {
        Some(track) => PlayerState::Active {
            track,
            measured_at: Instant::now(),
        },
        None => PlayerState::Hidden,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::channel::mpsc::{UnboundedSender, unbounded};
    use gpui::{
        TestAppContext,
        http_client::{FakeHttpClient, Response},
    };
    use std::{
        cell::RefCell,
        sync::{
            Arc, Mutex, PoisonError,
            atomic::{AtomicBool, Ordering},
        },
    };

    const PLAYING_ELSEWHERE: &str = r#"{"is_playing":true,"shuffle_state":false,"progress_ms":1000,
        "item":{"uri":"spotify:track:2","name":"On the phone","duration_ms":200000,
        "artists":[{"name":"A"}],"album":{"name":"B","images":[]}}}"#;
    const PLAYING: &str = r#"{"is_playing":true,"is_shuffling":false,"position_seconds":84.5,
        "duration_milliseconds":221000,"uri":"spotify:track:1","name":"Midnight Drive","artist":"The Example Band",
        "album":"Night Songs","cover_url":"https://i.scdn.co/image/1"}"#;

    fn playing_track() -> Track {
        serde_json::from_str(PLAYING).expect("the track should be valid")
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn test_reads_the_answers_of_the_script() {
        let state = parse_output(true, PLAYING, "").expect("a playing song is a valid answer");
        assert!(matches!(state, PlayerState::Active { track, .. } if track == playing_track()));

        let state = parse_output(true, "null\n", "").expect("a closed Spotify is a valid answer");
        assert!(matches!(state, PlayerState::Hidden));

        let state = parse_output(
            false,
            "",
            "execution error: Error: Not authorized to send Apple events to Spotify. (-1743)",
        )
        .expect("a missing permission is a valid answer");
        assert!(matches!(state, PlayerState::NotAllowed));

        assert!(parse_output(false, "", "execution error: Error: Oops (-600)").is_err());
        assert!(parse_output(true, "not json", "").is_err());
    }

    /// Stands in for the Spotify app and Spotify's servers.
    struct Fake {
        changes: UnboundedSender<PlaybackChange>,
        player: Entity<Player>,
        /// The requests that changed something.
        requests: Arc<Mutex<Vec<String>>>,
        devices: Arc<Mutex<&'static str>>,
        /// Spotify has forgotten Kade's own player, and nothing else is active.
        is_kade_gone: Arc<AtomicBool>,
    }

    thread_local! {
        static APP_COMMANDS: RefCell<Vec<Command>> = const { RefCell::new(Vec::new()) };
    }

    const OWN_DEVICE: &str = r#"{"id":"kade","name":"Kade","type":"Computer","is_active":true,
        "is_restricted":false}"#;
    const APP_DEVICE: &str = r#"{"id":"app","name":"Mac","type":"Computer","is_active":false,
        "is_restricted":false}"#;

    fn fake_app(command: Option<Command>, _: BackgroundExecutor) -> Task<Result<PlayerState>> {
        APP_COMMANDS.with_borrow_mut(|commands| commands.extend(command));
        let mut track = playing_track();
        track.name = "In the app".into();
        Task::ready(Ok(PlayerState::Active {
            track,
            measured_at: Instant::now(),
        }))
    }

    impl Fake {
        fn new(is_logged_in: bool, cx: &mut TestAppContext) -> Self {
            APP_COMMANDS.with_borrow_mut(Vec::clear);
            let requests = Arc::new(Mutex::new(Vec::new()));
            let devices = Arc::new(Mutex::new(r#"{"devices":[]}"#));
            let is_kade_gone = Arc::new(AtomicBool::new(false));
            let (changes, receiver) = unbounded();
            let player = cx.update(|cx| {
                cx.set_global(db::AppDatabase::test_new());
                let settings = SettingsStore::test(cx);
                cx.set_global(settings);
                let (requests, devices) = (requests.clone(), devices.clone());
                let is_kade_gone = is_kade_gone.clone();
                cx.set_http_client(FakeHttpClient::create(move |request| {
                    let (requests, devices) = (requests.clone(), devices.clone());
                    let is_kade_gone = is_kade_gone.load(Ordering::SeqCst);
                    async move {
                        let path = request.uri().path();
                        let body = match path {
                            "/api/token" => r#"{"access_token":"token","expires_in":3600}"#,
                            "/v1/me/player/devices" => {
                                *devices.lock().unwrap_or_else(PoisonError::into_inner)
                            }
                            _ => PLAYING_ELSEWHERE,
                        };
                        if request.method() == "PUT" && is_kade_gone {
                            let error = match request.uri().query() {
                                None => Some(
                                    r#"{"error":{"message":"None","reason":"NO_ACTIVE_DEVICE"}}"#,
                                ),
                                Some("device_id=kade") => {
                                    Some(r#"{"error":{"message":"Device not found"}}"#)
                                }
                                Some(_) => None,
                            };
                            if let Some(error) = error {
                                return Ok(Response::builder().status(404).body(error.into())?);
                            }
                        }
                        if request.method() == "PUT" {
                            requests
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(path.to_string());
                        }
                        Ok(Response::builder().status(200).body(body.into())?)
                    }
                }));
                Player::set_global(receiver, cx);
                let player = Player::global(cx).expect("the player was just set");
                player.update(cx, |player, _| {
                    player.refresh_task = None;
                    player.ask_app = fake_app;
                });
                if is_logged_in {
                    Account::global(cx).update(cx, |account, cx| account.log_in_for_test(cx));
                }
                player
            });
            cx.executor().allow_parking();
            cx.run_until_parked();
            player.update(cx, |player, _| player.refresh_task = None);
            Self {
                changes,
                player,
                requests,
                devices,
                is_kade_gone,
            }
        }

        fn report(&self, change: PlaybackChange, cx: &mut TestAppContext) {
            self.changes
                .unbounded_send(change)
                .expect("the player should listen");
            cx.run_until_parked();
        }

        fn wait(&self, time: Duration, cx: &mut TestAppContext) {
            cx.executor().advance_clock(time);
            cx.run_until_parked();
        }

        fn play_in_kade(&self, cx: &mut TestAppContext) {
            self.player.update(cx, |player, cx| {
                player.own_device = Some("kade".into());
                player.handle_web_player(WebPlayerEvent::State(Some(playing_track())), cx);
            });
        }

        fn song(&self, cx: &mut TestAppContext) -> Option<(String, bool)> {
            self.player.read_with(cx, |player, _| match player.state() {
                PlayerState::Active { track, .. } => {
                    Some((track.name.to_string(), track.is_playing))
                }
                _ => None,
            })
        }
    }

    fn song(name: &str, is_playing: bool) -> Option<(String, bool)> {
        Some((name.to_string(), is_playing))
    }

    #[gpui::test]
    async fn test_the_open_app_is_the_only_player(cx: &mut TestAppContext) {
        let fake = Fake::new(true, cx);
        fake.report(PlaybackChange::Opened, cx);
        fake.wait(SETTLE_TIME, cx);
        assert_eq!(fake.song(cx), song("In the app", true));

        fake.player.update(cx, |player, cx| {
            player.start_web_player(cx);
            assert!(player.web_player.is_none());
            assert_eq!(player.error, None, "it was not even tried");
            for command in [Command::Next, Command::PlayPause] {
                player.run(command, cx);
            }
            player.seek(Duration::from_secs(5), cx);
        });
        cx.run_until_parked();
        APP_COMMANDS.with_borrow(|commands| {
            assert_eq!(
                *commands,
                [
                    Command::Next,
                    Command::PlayPause,
                    Command::Seek(Duration::from_secs(5))
                ]
            );
        });
        assert!(
            fake.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
        );
    }

    #[gpui::test]
    async fn test_a_paused_player_of_kade_does_not_hide_the_app(cx: &mut TestAppContext) {
        let fake = Fake::new(true, cx);
        fake.player.update(cx, |player, cx| {
            let mut track = playing_track();
            track.is_playing = false;
            player.handle_web_player(WebPlayerEvent::State(Some(track)), cx);
        });
        assert_eq!(fake.song(cx), song("Midnight Drive", false));

        fake.report(PlaybackChange::Opened, cx);
        fake.wait(SETTLE_TIME, cx);
        assert_eq!(fake.song(cx), song("In the app", true));
    }

    #[gpui::test]
    async fn test_the_app_takes_over_the_music_of_kade(cx: &mut TestAppContext) {
        let fake = Fake::new(true, cx);
        fake.play_in_kade(cx);
        fake.report(PlaybackChange::Opened, cx);
        fake.wait(TAKE_OVER_INTERVAL, cx);
        assert_eq!(
            fake.song(cx),
            song("Midnight Drive", true),
            "Kade goes on until the app is ready"
        );

        let devices: &'static str =
            Box::leak(format!(r#"{{"devices":[{OWN_DEVICE},{APP_DEVICE}]}}"#).into_boxed_str());
        *fake.devices.lock().unwrap_or_else(PoisonError::into_inner) = devices;
        fake.wait(TAKE_OVER_INTERVAL, cx);
        assert_eq!(
            *fake.requests.lock().unwrap_or_else(PoisonError::into_inner),
            ["/v1/me/player"]
        );
        fake.wait(SETTLE_TIME, cx);
        assert_eq!(fake.song(cx), song("In the app", true));
        fake.player
            .read_with(cx, |player, _| assert!(!player.plays_here));
    }

    #[gpui::test]
    async fn test_kade_stops_if_the_app_never_becomes_ready(cx: &mut TestAppContext) {
        let fake = Fake::new(true, cx);
        fake.play_in_kade(cx);
        fake.report(PlaybackChange::Opened, cx);
        for _ in 0..=TAKE_OVER_TIMEOUT.as_secs() {
            fake.wait(TAKE_OVER_INTERVAL, cx);
        }
        fake.player.read_with(cx, |player, _| {
            assert!(player.is_app_open && !player.plays_here)
        });
    }

    #[gpui::test]
    async fn test_closing_the_app_leaves_a_paused_song_with_a_login(cx: &mut TestAppContext) {
        for is_logged_in in [false, true] {
            let fake = Fake::new(is_logged_in, cx);
            fake.report(PlaybackChange::Opened, cx);
            fake.wait(SETTLE_TIME, cx);
            assert_eq!(fake.song(cx), song("In the app", true));

            fake.report(PlaybackChange::Closed, cx);
            let left = is_logged_in.then(|| ("In the app".to_string(), false));
            assert_eq!(fake.song(cx), left);
            assert!(
                fake.requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_empty(),
                "nothing starts to play by itself"
            );

            // The music can be on another device.
            fake.wait(CLOSE_DELAY, cx);
            let elsewhere = is_logged_in.then(|| ("On the phone".to_string(), true));
            assert_eq!(fake.song(cx), elsewhere);
        }
    }

    #[gpui::test]
    async fn test_uses_the_login_if_controlling_the_app_is_not_allowed(cx: &mut TestAppContext) {
        let fake = Fake::new(true, cx);
        fake.player.update(cx, |player, _| {
            player.ask_app = |_, _| Task::ready(Ok(PlayerState::NotAllowed));
        });
        fake.report(PlaybackChange::Opened, cx);
        fake.wait(SETTLE_TIME, cx);
        fake.wait(Duration::ZERO, cx);
        assert_eq!(fake.song(cx), song("On the phone", true));
        fake.player.update(cx, |player, cx| {
            player.start_web_player(cx);
            assert_eq!(player.error, None, "there is still only one player");
        });
    }

    #[gpui::test]
    async fn test_replaces_its_own_player_when_spotify_has_forgotten_it(cx: &mut TestAppContext) {
        let fake = Fake::new(true, cx);
        fake.is_kade_gone.store(true, Ordering::SeqCst);
        *fake.devices.lock().unwrap_or_else(PoisonError::into_inner) =
            Box::leak(format!(r#"{{"devices":[{APP_DEVICE}]}}"#).into_boxed_str());
        let playing = fake.player.update(cx, |player, cx| {
            // A test can't open the page of the player, and failing to would clear the device.
            player.is_enabled = false;
            player.own_device = Some("kade".into());
            let api = player.api(cx).expect("the test is logged in");
            player.play(Play::All("spotify:playlist:1".into()), api, cx)
        });
        playing
            .await
            .expect("should play on the device that is left");
        fake.player
            .read_with(cx, |player, _| assert_eq!(player.own_device, None));
        assert_eq!(
            *fake.requests.lock().unwrap_or_else(PoisonError::into_inner),
            ["/v1/me/player/play"]
        );
    }

    #[test]
    fn test_recognizes_logins_that_cannot_play() {
        assert!(is_missing_permission("Invalid token scopes."));
        assert!(!is_missing_permission("Authentication failed"));
    }

    #[test]
    fn test_position_only_moves_while_playing() {
        let mut track = playing_track();
        let minute = Duration::from_secs(60);
        assert_eq!(track.position_after(minute), Duration::from_millis(144_500));
        assert_eq!(track.position_after(minute * 10), track.duration());

        track.is_playing = false;
        assert_eq!(track.position_after(minute), Duration::from_millis(84_500));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn test_commands_for_the_script() {
        assert_eq!(Command::Next.arguments(), ["next"]);
        assert_eq!(
            Command::Seek(Duration::from_millis(84_500)).arguments(),
            ["seek", "84.5"]
        );
        assert_eq!(
            Command::SetShuffle(true).arguments(),
            ["set_shuffle", "true"]
        );
    }

    #[test]
    fn test_an_old_answer_does_not_undo_shuffle() {
        let now = Instant::now();
        let mut chosen = Some((true, now));
        for _ in 0..2 {
            let mut old_answer = playing_track();
            keep_chosen_shuffle(&mut old_answer, &mut chosen);
            assert!(old_answer.is_shuffling);
        }

        // By then, Spotify must have changed it.
        let Some(long_ago) = now.checked_sub(SHUFFLE_DELAY) else {
            return;
        };
        let mut chosen = Some((true, long_ago));
        let mut answer = playing_track();
        keep_chosen_shuffle(&mut answer, &mut chosen);
        assert!(!answer.is_shuffling);
        assert_eq!(chosen, None);
    }

    #[test]
    fn test_only_loads_covers_over_https() {
        let mut track = playing_track();
        assert!(track.cover_url().is_some());
        for url in [None, Some(""), Some("file:///etc/passwd")] {
            track.cover_url = url.map(Into::into);
            assert_eq!(track.cover_url(), None);
        }
    }

    #[test]
    fn test_asks_rarely_what_other_devices_play() {
        let seconds = Duration::from_secs;
        assert_eq!(time_until_next_look(false, None), None);
        assert_eq!(time_until_next_look(true, None), Some(seconds(10)));
        assert_eq!(
            time_until_next_look(false, Some(seconds(200))),
            Some(seconds(30))
        );
        assert_eq!(
            time_until_next_look(true, Some(seconds(4))),
            Some(seconds(5))
        );
    }
}
