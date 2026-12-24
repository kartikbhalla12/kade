use crate::{
    account::{Account, Login, REDIRECT_URI},
    player::{Command, Player, PlayerState, Track},
    spotify_button::{command_button, play_button, render_cover},
    web_api::{Row, RowAction, WebApi},
};
use gpui::{
    AnyElement, App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Render, SharedString, Subscription, Task, Window, relative,
};
use std::time::Duration;
use ui::{Divider, Tooltip, prelude::*};
use ui_input::{ErasedEditorEvent, InputField};

const AUTOMATION_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation";
const DASHBOARD_URL: &str = "https://developer.spotify.com/dashboard";
const SEARCH_DELAY: Duration = Duration::from_millis(350);
/// How long Spotify needs until its queue and devices show a change.
const CHANGE_DELAY: Duration = Duration::from_millis(700);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Playlists,
    LikedSongs,
    UpNext,
    Devices,
}

impl Tab {
    const ALL: [Self; 4] = [
        Self::Playlists,
        Self::LikedSongs,
        Self::UpNext,
        Self::Devices,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Playlists => "Playlists",
            Self::LikedSongs => "Liked Songs",
            Self::UpNext => "Up Next",
            Self::Devices => "Devices",
        }
    }

    fn empty_message(self) -> &'static str {
        match self {
            Self::Playlists => "No playlists",
            Self::LikedSongs => "No liked songs",
            Self::UpNext => "Nothing is up next",
            Self::Devices => "No devices found",
        }
    }
}

enum Rows {
    Loading,
    Loaded(Vec<Row>),
    Failed(SharedString),
}

struct LikedState {
    uri: SharedString,
    is_liked: Option<bool>,
}

pub(crate) struct PlayerPopover {
    player: Entity<Player>,
    account: Entity<Account>,
    focus_handle: FocusHandle,
    client_id_field: Entity<InputField>,
    search_field: Entity<InputField>,
    is_showing_setup: bool,
    was_logged_in: bool,
    tab: Tab,
    rows: Rows,
    rows_task: Option<Task<()>>,
    liked: Option<LikedState>,
    liked_task: Option<Task<()>>,
    action_error: Option<SharedString>,
    action_task: Option<Task<()>>,
    _position_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl PlayerPopover {
    pub fn new(player: Entity<Player>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Moving within a song is not reported.
        player.update(cx, |player, cx| player.refresh(Duration::ZERO, cx));
        let account = Account::global(cx);
        let client_id_field = cx.new(|cx| InputField::new(window, cx, "Client ID"));
        let client_id = account.read(cx).client_id().clone();
        if !client_id.is_empty() {
            client_id_field.update(cx, |field, cx| field.set_text(&client_id, window, cx));
        }
        let search_field = cx.new(|cx| {
            InputField::new(window, cx, "Search songs, artists and playlists")
                .start_icon(IconName::MagnifyingGlass)
        });
        let search_editor = search_field.read(cx).editor().clone();
        let this = cx.weak_entity();
        let subscriptions = vec![
            cx.observe(&player, |this: &mut Self, player, cx| {
                if matches!(player.read(cx).state(), PlayerState::Hidden) {
                    cx.emit(DismissEvent);
                }
                this.update_liked(cx);
                cx.notify();
            }),
            cx.observe(&account, |this: &mut Self, _, cx| this.account_changed(cx)),
            search_editor.subscribe(
                Box::new(move |event, _, cx| {
                    if event == ErasedEditorEvent::BufferEdited {
                        this.update(cx, |this, cx| this.load_rows(SEARCH_DELAY, cx))
                            .ok();
                    }
                }),
                window,
                cx,
            ),
        ];
        let mut this = Self {
            player,
            account: account.clone(),
            focus_handle: cx.focus_handle(),
            client_id_field,
            search_field,
            is_showing_setup: false,
            was_logged_in: false,
            tab: Tab::Playlists,
            rows: Rows::Loading,
            rows_task: None,
            liked: None,
            liked_task: None,
            action_error: None,
            action_task: None,
            _position_task: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }),
            _subscriptions: subscriptions,
        };
        account.update(cx, |account, cx| account.read_saved_login(cx));
        this.account_changed(cx);
        this
    }

    fn api(&self, cx: &App) -> Option<WebApi> {
        match self.account.read(cx).login() {
            Login::LoggedIn(api) => Some(api.clone()),
            _ => None,
        }
    }

    fn account_changed(&mut self, cx: &mut Context<Self>) {
        let is_logged_in = self.api(cx).is_some();
        if is_logged_in && !self.was_logged_in {
            self.is_showing_setup = false;
            self.load_rows(Duration::ZERO, cx);
            self.update_liked(cx);
        } else if !is_logged_in {
            self.rows_task = None;
            self.liked = None;
        }
        self.was_logged_in = is_logged_in;
        cx.notify();
    }

    fn load_rows(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(api) = self.api(cx) else {
            return;
        };
        let search = self.search_field.read(cx).text(cx).trim().to_string();
        let tab = self.tab;
        self.rows = Rows::Loading;
        self.rows_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let result = cx
                .background_spawn(async move {
                    if !search.is_empty() {
                        return api.search(&search).await;
                    }
                    match tab {
                        Tab::Playlists => api.playlists().await,
                        Tab::LikedSongs => api.liked_songs().await,
                        Tab::UpNext => api.queue().await,
                        Tab::Devices => api.devices().await,
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.rows = match result {
                    Ok(rows) => Rows::Loaded(rows),
                    Err(error) => Rows::Failed(this.describe_error(error, cx)),
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn describe_error(&self, error: anyhow::Error, cx: &mut Context<Self>) -> SharedString {
        log::error!("Spotify request failed: {error:#}");
        self.account
            .update(cx, |account, cx| account.handle_error(&error, cx));
        error.to_string().into()
    }

    fn select_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        if !self.search_field.read(cx).is_empty(cx) {
            self.search_field
                .update(cx, |field, cx| field.clear(window, cx));
        }
        self.load_rows(Duration::ZERO, cx);
    }

    fn run_row(&mut self, action: RowAction, cx: &mut Context<Self>) {
        let Some(api) = self.api(cx) else {
            return;
        };
        self.action_error = None;
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { api.run(&action).await })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.player
                            .update(cx, |player, cx| player.refresh(CHANGE_DELAY, cx));
                        let shows_changes = matches!(this.tab, Tab::UpNext | Tab::Devices);
                        if shows_changes && this.search_field.read(cx).is_empty(cx) {
                            this.load_rows(CHANGE_DELAY, cx);
                        }
                    }
                    Err(error) => this.action_error = Some(this.describe_error(error, cx)),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Asks Spotify whether the user likes the current song, once per song.
    fn update_liked(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api(cx) else {
            return;
        };
        let uri = match self.player.read(cx).state() {
            PlayerState::Active { track, .. } if track.uri.starts_with("spotify:track:") => {
                track.uri.clone()
            }
            _ => {
                self.liked = None;
                return;
            }
        };
        if self.liked.as_ref().is_some_and(|liked| liked.uri == uri) {
            return;
        }
        self.liked = Some(LikedState {
            uri: uri.clone(),
            is_liked: None,
        });
        self.liked_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let uri = uri.clone();
                    async move { api.is_liked(&uri).await }
                })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(is_liked) => this.set_liked_state(&uri, is_liked, cx),
                Err(error) => {
                    this.describe_error(error, cx);
                }
            })
            .ok();
        }));
    }

    fn set_liked_state(&mut self, uri: &SharedString, is_liked: bool, cx: &mut Context<Self>) {
        if let Some(liked) = self.liked.as_mut().filter(|liked| liked.uri == *uri) {
            liked.is_liked = Some(is_liked);
            cx.notify();
        }
    }

    fn toggle_liked(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api(cx) else {
            return;
        };
        let Some((uri, was_liked)) = self
            .liked
            .as_ref()
            .and_then(|liked| Some((liked.uri.clone(), liked.is_liked?)))
        else {
            return;
        };
        self.set_liked_state(&uri, !was_liked, cx);
        self.action_error = None;
        self.liked_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let uri = uri.clone();
                    async move { api.set_liked(&uri, !was_liked).await }
                })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(()) => {
                    if this.tab == Tab::LikedSongs && this.search_field.read(cx).is_empty(cx) {
                        this.load_rows(CHANGE_DELAY, cx);
                    }
                }
                Err(error) => {
                    this.set_liked_state(&uri, was_liked, cx);
                    this.action_error = Some(this.describe_error(error, cx));
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn log_in(&mut self, cx: &mut Context<Self>) {
        let client_id = self.client_id_field.read(cx).text(cx);
        self.account
            .update(cx, |account, cx| account.log_in(&client_id, cx));
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_showing_setup && matches!(self.account.read(cx).login(), Login::LoggedOut { .. })
        {
            self.log_in(cx);
        }
    }

    fn render_track(&self, track: &Track, position: Duration, cx: &Context<Self>) -> AnyElement {
        let duration = track.duration();
        let progress = if duration.is_zero() {
            0.
        } else {
            position.as_secs_f32() / duration.as_secs_f32()
        };
        let time_label = |time: Duration| {
            Label::new(format_time(time))
                .size(LabelSize::Small)
                .color(Color::Muted)
        };
        let is_liked = self.liked.as_ref().and_then(|liked| liked.is_liked);
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(render_cover(track.cover_url(), px(72.)))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(
                                Label::new(track.name.clone())
                                    .weight(FontWeight::SEMIBOLD)
                                    .truncate(),
                            )
                            .child(
                                Label::new(track.artist.clone())
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                            .child(
                                Label::new(track.album.clone())
                                    .size(LabelSize::Small)
                                    .color(Color::Placeholder)
                                    .truncate(),
                            ),
                    )
                    .when_some(is_liked, |this, is_liked| {
                        let (icon, color, label) = if is_liked {
                            (
                                IconName::HeartFilled,
                                Color::Success,
                                "Remove from Liked Songs",
                            )
                        } else {
                            (IconName::Heart, Color::Muted, "Add to Liked Songs")
                        };
                        this.child(
                            IconButton::new("spotify-like", icon)
                                .icon_size(IconSize::Small)
                                .icon_color(color)
                                .aria_label(label)
                                .tooltip(Tooltip::text(label))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_liked(cx))),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(time_label(position))
                    .child(
                        div()
                            .flex_1()
                            .h_1()
                            .rounded_full()
                            .bg(cx.theme().colors().element_selected)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(progress))
                                    .rounded_full()
                                    .bg(cx.theme().colors().text_accent),
                            ),
                    )
                    .child(time_label(duration)),
            )
            .child(
                h_flex()
                    .justify_center()
                    .gap_3()
                    .child(
                        command_button(
                            "spotify-player-shuffle",
                            IconName::Shuffle,
                            if track.is_shuffling {
                                "Turn Off Shuffle"
                            } else {
                                "Turn On Shuffle"
                            },
                            Command::ToggleShuffle,
                            &self.player,
                        )
                        .icon_color(if track.is_shuffling {
                            Color::Accent
                        } else {
                            Color::Muted
                        }),
                    )
                    .child(command_button(
                        "spotify-player-previous",
                        IconName::SkipPrevious,
                        "Previous Song",
                        Command::Previous,
                        &self.player,
                    ))
                    .child(play_button("spotify-player-play", track, &self.player))
                    .child(command_button(
                        "spotify-player-next",
                        IconName::SkipNext,
                        "Next Song",
                        Command::Next,
                        &self.player,
                    )),
            )
            .into_any_element()
    }

    fn render_not_allowed(&self) -> AnyElement {
        let player = self.player.clone();
        v_flex()
            .gap_2()
            .child(Label::new("Kade needs permission to control Spotify"))
            .child(
                Label::new("In System Settings, open Automation and turn on Spotify under Kade.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("spotify-open-settings", "Open System Settings")
                            .on_click(|_, _, cx| cx.open_url(AUTOMATION_SETTINGS_URL)),
                    )
                    .child(Button::new("spotify-try-again", "Try Again").on_click(
                        move |_, _, cx| {
                            player.update(cx, |player, cx| player.refresh(Duration::ZERO, cx));
                        },
                    )),
            )
            .into_any_element()
    }

    fn render_account(&self, cx: &Context<Self>) -> AnyElement {
        match self.account.read(cx).login() {
            Login::Unknown | Login::Reading => Label::new("Reading your Spotify login…")
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element(),
            Login::LoggedOut { error } => {
                let error = error.clone();
                if self.is_showing_setup {
                    self.render_setup(error, cx)
                } else {
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .child(
                                    Label::new("Search, playlists and Liked Songs")
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Button::new("spotify-show-setup", "Log In…")
                                        .style(ButtonStyle::Filled)
                                        .label_size(LabelSize::Small)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.is_showing_setup = true;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .children(error.map(render_error))
                        .into_any_element()
                }
            }
            Login::WaitingForBrowser => h_flex()
                .justify_between()
                .child(
                    Label::new("Continue in your browser")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    Button::new("spotify-cancel-login", "Cancel")
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.account
                                .update(cx, |account, cx| account.cancel_login(cx));
                        })),
                )
                .into_any_element(),
            Login::LoggedIn(_) => self.render_library(cx),
        }
    }

    fn render_setup(&self, error: Option<SharedString>, cx: &Context<Self>) -> AnyElement {
        let step = |text: &'static str| Label::new(text).size(LabelSize::Small);
        v_flex()
            .gap_2()
            .child(Label::new("Log in to Spotify").weight(FontWeight::SEMIBOLD))
            .child(
                Label::new(
                    "You need Spotify Premium and your own Spotify app, which is free to create.",
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(step("1. Create an app"))
                    .child(
                        Button::new("spotify-open-dashboard", "Open Dashboard")
                            .label_size(LabelSize::Small)
                            .end_icon(Icon::new(IconName::ArrowUpRight).size(IconSize::XSmall))
                            .on_click(|_, _, cx| cx.open_url(DASHBOARD_URL)),
                    ),
            )
            .child(step("2. Give it this redirect URI"))
            .child(
                h_flex()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(cx.theme().colors().editor_background)
                    .child(
                        Label::new(REDIRECT_URI)
                            .size(LabelSize::Small)
                            .buffer_font(cx),
                    )
                    .child(
                        IconButton::new("spotify-copy-redirect", IconName::Copy)
                            .icon_size(IconSize::Small)
                            .aria_label("Copy Redirect URI")
                            .tooltip(Tooltip::text("Copy"))
                            .on_click(|_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    REDIRECT_URI.to_string(),
                                ))
                            }),
                    ),
            )
            .child(step("3. Paste the app's Client ID"))
            .child(self.client_id_field.clone())
            .children(error.map(render_error))
            .child(
                h_flex()
                    .justify_end()
                    .gap_1()
                    .child(
                        Button::new("spotify-setup-back", "Back")
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.is_showing_setup = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("spotify-log-in", "Log In")
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, _, cx| this.log_in(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_library(&self, cx: &Context<Self>) -> AnyElement {
        let is_searching = !self.search_field.read(cx).is_empty(cx);
        let message = |text: SharedString| {
            h_flex()
                .h_16()
                .justify_center()
                .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
                .into_any_element()
        };
        let rows = match &self.rows {
            Rows::Loading => message("Loading…".into()),
            Rows::Failed(error) => message(error.clone()),
            Rows::Loaded(rows) if rows.is_empty() => message(if is_searching {
                "Nothing found".into()
            } else {
                self.tab.empty_message().into()
            }),
            Rows::Loaded(rows) => v_flex()
                .id("spotify-rows")
                .max_h(px(260.))
                .overflow_y_scroll()
                .children(
                    rows.iter()
                        .enumerate()
                        .map(|(ix, row)| self.render_row(ix, row, cx)),
                )
                .into_any_element(),
        };
        v_flex()
            .gap_2()
            .child(self.search_field.clone())
            .child(h_flex().gap_1().children(Tab::ALL.map(|tab| {
                Button::new(tab.label(), tab.label())
                    .label_size(LabelSize::Small)
                    .toggle_state(!is_searching && self.tab == tab)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_tab(tab, window, cx);
                    }))
            })))
            .children(self.action_error.clone().map(render_error))
            .child(rows)
            .child(Divider::horizontal())
            .child(
                h_flex().justify_end().child(
                    Button::new("spotify-log-out", "Log Out")
                        .label_size(LabelSize::Small)
                        .color(Color::Muted)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.account.update(cx, |account, cx| account.log_out(cx));
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_row(&self, ix: usize, row: &Row, cx: &Context<Self>) -> AnyElement {
        let action = row.action.clone();
        let is_device = matches!(action, RowAction::MoveTo(_));
        h_flex()
            .id(("spotify-row", ix))
            .flex_none()
            .gap_2()
            .px_1()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
            .child(if is_device {
                h_flex()
                    .size(px(32.))
                    .justify_center()
                    .child(
                        Icon::new(IconName::Screen)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .into_any_element()
            } else {
                render_cover(row.cover_url.clone(), px(32.))
            })
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(Label::new(row.title.clone()).truncate())
                    .child(
                        Label::new(row.detail.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.run_row(action.clone(), cx)))
            .into_any_element()
    }
}

fn render_error(error: SharedString) -> AnyElement {
    Label::new(error)
        .size(LabelSize::Small)
        .color(Color::Error)
        .into_any_element()
}

fn format_time(time: Duration) -> String {
    let seconds = time.as_secs();
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

impl EventEmitter<DismissEvent> for PlayerPopover {}

impl Focusable for PlayerPopover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PlayerPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let player = self.player.read(cx);
        let content = match player.state() {
            PlayerState::Hidden => gpui::Empty.into_any_element(),
            PlayerState::NotAllowed => self.render_not_allowed(),
            PlayerState::Active { track, .. } => {
                self.render_track(track, player.position().unwrap_or_default(), cx)
            }
        };
        v_flex()
            .key_context("SpotifyPlayer")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(Self::confirm))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .elevation_2(cx)
            .occlude()
            .w(px(380.))
            .p_3()
            .gap_3()
            .child(content)
            .child(Divider::horizontal())
            .child(self.render_account(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_formats_times() {
        for (seconds, expected) in [(0, "0:00"), (84, "1:24"), (221, "3:41"), (3725, "1:02:05")] {
            assert_eq!(format_time(Duration::from_secs(seconds)), expected);
        }
    }
}
