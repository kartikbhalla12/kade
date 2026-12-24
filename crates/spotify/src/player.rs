use anyhow::{Context as _, Result};
use gpui::{App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Task};
use serde::Deserialize;
use settings::{Settings as _, SettingsStore};
use std::time::{Duration, Instant};
use util::command::new_command;
use workspace::StatusBarSettings;

const PLAYER_SCRIPT: &str = include_str!("player_script.js");
/// Spotify reports a change before it has finished it. Asking a Spotify that is about to quit
/// would also start it again.
const SETTLE_TIME: Duration = Duration::from_millis(400);
/// What macOS answers when the user has not allowed Kade to control Spotify.
const NOT_ALLOWED_ERROR: &str = "-1743";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    PlayPause,
    Next,
    Previous,
    ToggleShuffle,
    Seek(Duration),
}

impl Command {
    fn arguments(self) -> Vec<String> {
        let name = match self {
            Self::PlayPause => "play_pause",
            Self::Next => "next",
            Self::Previous => "previous",
            Self::ToggleShuffle => "toggle_shuffle",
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
    position_seconds: f64,
    duration_milliseconds: f64,
    pub uri: SharedString,
    pub name: SharedString,
    pub artist: SharedString,
    pub album: SharedString,
    cover_url: Option<SharedString>,
}

impl Track {
    pub fn duration(&self) -> Duration {
        Duration::try_from_secs_f64(self.duration_milliseconds / 1000.).unwrap_or_default()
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
    NotAllowed,
    Active {
        track: Track,
        measured_at: Instant,
    },
}

pub(crate) struct Player {
    state: PlayerState,
    is_enabled: bool,
    refresh_task: Option<Task<()>>,
    _change_task: Task<()>,
    _settings_subscription: Subscription,
}

struct GlobalPlayer(Entity<Player>);

impl Global for GlobalPlayer {}

impl Player {
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalPlayer>()
            .map(|player| player.0.clone())
    }

    pub fn set_global(
        mut changes: futures::channel::mpsc::UnboundedReceiver<crate::PlaybackChange>,
        cx: &mut App,
    ) {
        use futures::StreamExt as _;

        let player = cx.new(|cx: &mut Context<Self>| {
            let mut this = Self {
                state: PlayerState::Hidden,
                is_enabled: StatusBarSettings::get_global(cx).spotify_button,
                refresh_task: None,
                _change_task: cx.spawn(async move |this, cx| {
                    while let Some(change) = changes.next().await {
                        let is_alive = this.update(cx, |this, cx| match change {
                            crate::PlaybackChange::Stopped => {
                                this.refresh_task = None;
                                this.set_state(PlayerState::Hidden, cx);
                            }
                            crate::PlaybackChange::Changed => this.refresh(SETTLE_TIME, cx),
                        });
                        if is_alive.is_err() {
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

    pub fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        // Not in `refresh_task`, where a change of song would cancel it.
        cx.spawn(async move |this, cx| {
            let result = run_script(Some(command)).await;
            this.update(cx, |this, cx| this.apply(result, cx)).ok();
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
        cx.spawn(async move |this, cx| {
            let result = run_script(Some(Command::Seek(position))).await;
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
            self.set_state(PlayerState::Hidden, cx);
            return;
        }
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let result = run_script(None).await;
            this.update(cx, |this, cx| this.apply(result, cx)).ok();
        }));
    }

    fn apply(&mut self, result: Result<PlayerState>, cx: &mut Context<Self>) {
        match result {
            Ok(state) => self.set_state(state, cx),
            Err(error) => {
                log::error!("Spotify did not answer: {error:#}");
                self.set_state(PlayerState::Hidden, cx);
            }
        }
    }

    fn set_state(&mut self, state: PlayerState, cx: &mut Context<Self>) {
        self.state = state;
        cx.notify();
    }
}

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

    const PLAYING: &str = r#"{"is_playing":true,"is_shuffling":false,"position_seconds":84.5,
        "duration_milliseconds":221000,"uri":"spotify:track:1","name":"Midnight Drive","artist":"The Example Band",
        "album":"Night Songs","cover_url":"https://i.scdn.co/image/1"}"#;

    fn playing_track() -> Track {
        serde_json::from_str(PLAYING).expect("the track should be valid")
    }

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

    #[test]
    fn test_position_only_moves_while_playing() {
        let mut track = playing_track();
        let minute = Duration::from_secs(60);
        assert_eq!(track.position_after(minute), Duration::from_millis(144_500));
        assert_eq!(track.position_after(minute * 10), track.duration());

        track.is_playing = false;
        assert_eq!(track.position_after(minute), Duration::from_millis(84_500));
    }

    #[test]
    fn test_commands_for_the_script() {
        assert_eq!(Command::Next.arguments(), ["next"]);
        assert_eq!(
            Command::Seek(Duration::from_millis(84_500)).arguments(),
            ["seek", "84.5"]
        );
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
}
