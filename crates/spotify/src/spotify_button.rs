use crate::{
    player::{Command, Player, PlayerState, Track},
    player_popover::PlayerPopover,
};
use gpui::{
    Anchor, AnyElement, App, Context, Entity, ObjectFit, Render, SharedString, Subscription,
    Window, img,
};
use settings::{Settings as _, SpotifyControls};
use ui::{PopoverMenu, Tooltip, prelude::*};
use workspace::{HideStatusItem, ItemHandle, StatusBarSettings, StatusItemView};

/// Below this width, only the cover and the play button are shown.
const NARROW_WINDOW_WIDTH: Pixels = px(1000.);

pub struct SpotifyButton {
    player: Option<Entity<Player>>,
    _player_subscription: Option<Subscription>,
}

impl SpotifyButton {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let player = Player::global(cx);
        Self {
            _player_subscription: player
                .as_ref()
                .map(|player| cx.observe(player, |_, _, cx| cx.notify())),
            player,
        }
    }
}

pub(crate) fn render_cover(cover_url: Option<SharedString>, size: Pixels) -> AnyElement {
    let placeholder = move || {
        h_flex()
            .size(size)
            .justify_center()
            .child(
                Icon::new(IconName::Music)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    };
    match cover_url {
        Some(url) => img(url)
            .size(size)
            .flex_none()
            .rounded_sm()
            .object_fit(ObjectFit::Cover)
            .with_fallback(placeholder)
            .into_any_element(),
        None => placeholder(),
    }
}

pub(crate) fn command_button(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    command: Command,
    player: &Entity<Player>,
) -> IconButton {
    let player = player.clone();
    IconButton::new(id, icon)
        .icon_size(IconSize::Small)
        .aria_label(label)
        .tooltip(Tooltip::text(label))
        .on_click(move |_, _, cx| {
            player.update(cx, |player, cx| player.run(command, cx));
        })
}

pub(crate) fn play_button(id: &'static str, track: &Track, player: &Entity<Player>) -> IconButton {
    let (icon, label) = if track.is_playing {
        (IconName::DebugPause, "Pause")
    } else {
        (IconName::PlayFilled, "Play")
    };
    command_button(id, icon, label, Command::PlayPause, player)
}

impl Render for SpotifyButton {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(player) = self.player.clone() else {
            return div().hidden();
        };
        let popover_player = player.clone();
        let popover = PopoverMenu::new("spotify-player")
            .anchor(Anchor::BottomRight)
            .menu(move |window, cx| {
                let player = popover_player.clone();
                Some(cx.new(|cx| PlayerPopover::new(player, window, cx)))
            });

        match player.read(cx).state() {
            PlayerState::Hidden => div().hidden(),
            PlayerState::NotAllowed => div().child(
                popover.trigger_with_tooltip(
                    Button::new("spotify-not-allowed", "Spotify")
                        .label_size(LabelSize::Small)
                        .start_icon(
                            Icon::new(IconName::Warning)
                                .size(IconSize::Small)
                                .color(Color::Warning),
                        ),
                    Tooltip::text("Kade Needs Permission to Control Spotify"),
                ),
            ),
            PlayerState::Active { track, .. } => {
                let is_narrow = window.viewport_size().width < NARROW_WINDOW_WIDTH;
                let shows_all_controls = !is_narrow
                    && StatusBarSettings::get_global(cx).spotify_controls == SpotifyControls::All;
                let description: SharedString = if track.artist.is_empty() {
                    track.name.clone()
                } else {
                    format!("{} · {}", track.name, track.artist).into()
                };
                div().child(
                    h_flex()
                        .gap_1()
                        .child(render_cover(track.cover_url(), px(16.)))
                        .child(if is_narrow {
                            popover.trigger_with_tooltip(
                                IconButton::new("spotify-song", IconName::ChevronUp)
                                    .icon_size(IconSize::Small)
                                    .aria_label(description.clone()),
                                Tooltip::text(description),
                            )
                        } else {
                            popover.trigger_with_tooltip(
                                Button::new(
                                    "spotify-song",
                                    util::truncate_and_trailoff(&description, 40),
                                )
                                .label_size(LabelSize::Small),
                                Tooltip::text(description),
                            )
                        })
                        .when(shows_all_controls, |this| {
                            this.child(command_button(
                                "spotify-previous",
                                IconName::SkipPrevious,
                                "Previous Song",
                                Command::Previous,
                                &player,
                            ))
                        })
                        .child(play_button("spotify-play", track, &player))
                        .when(shows_all_controls, |this| {
                            this.child(command_button(
                                "spotify-next",
                                IconName::SkipNext,
                                "Next Song",
                                Command::Next,
                                &player,
                            ))
                        }),
                )
            }
        }
    }
}

impl StatusItemView for SpotifyButton {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings.status_bar.get_or_insert_default().spotify_button = Some(false);
        }))
    }
}
