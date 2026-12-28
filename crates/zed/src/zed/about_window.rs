use gpui::{
    App, AppContext as _, ClipboardItem, Context, FocusHandle, Focusable, FontWeight, Image,
    ImageFormat, SharedString, Task, TaskExt as _, TitlebarOptions, Window, WindowBounds,
    WindowKind, WindowOptions, img, point, px, size,
};
use release_channel::{AppCommitSha, ReleaseChannel};
use std::{sync::Arc, time::Duration};
use ui::{Navigable, NavigableEntry, prelude::*};
use util::ResultExt as _;

/// Ends with a `+` between releases, when the code is newer than that version.
const KADE_VERSION: &str = include_str!("../../KADE_VERSION");
const ZED_VERSION: &str = env!("CARGO_PKG_VERSION");
const CHANGELOG_URL: &str = "https://kade.kartikbhalla.dev/changelog";
const COPIED_DURATION: Duration = Duration::from_secs(2);
const WIDTH: Pixels = px(380.);
const ROW_HEIGHT: Pixels = px(30.);
/// Everything but the rows.
const BASE_HEIGHT: Pixels = px(268.);

struct PendingAboutWindow;

impl gpui::Global for PendingAboutWindow {}

#[derive(Debug, PartialEq)]
struct Details {
    version: SharedString,
    is_development: bool,
    rows: Vec<(&'static str, SharedString)>,
    full_commit: Option<String>,
}

impl Details {
    /// `commits` is how many there are since the release, and `date` the one of the last. Both are
    /// missing if git could not tell when Kade was built.
    fn new(
        version: &str,
        commits: Option<&str>,
        commit: Option<AppCommitSha>,
        date: Option<&str>,
    ) -> Self {
        let version = version.trim();
        let release = version.trim_end_matches('+');
        let is_development = release != version;
        let commit = commit.filter(|commit| !commit.full().is_empty());
        let mut rows = Vec::new();
        if is_development
            && let Some(count) = commits.and_then(|count| count.parse::<usize>().ok())
            && count > 0
        {
            let noun = if count == 1 { "commit" } else { "commits" };
            rows.push(("Build", format!("{count} {noun} after {release}").into()));
        }
        if let Some(commit) = &commit {
            let short = commit.short();
            let text = match date {
                Some(date) => format!("{short} · {}", date.trim_start_matches('0')),
                None => short,
            };
            rows.push(("Commit", text.into()));
        }
        rows.push(("Based on", format!("Zed {ZED_VERSION}").into()));
        Self {
            version: version.to_string().into(),
            is_development,
            rows,
            full_commit: commit.map(|commit| commit.full()),
        }
    }

    fn of_this_build(cx: &App) -> Self {
        Self::new(
            KADE_VERSION,
            option_env!("KADE_COMMITS_SINCE_RELEASE"),
            AppCommitSha::try_global(cx),
            option_env!("KADE_COMMIT_DATE"),
        )
    }

    fn to_copy(&self) -> String {
        let mut text = format!("Kade {}", self.version);
        if cfg!(debug_assertions) {
            text.push_str(" (debug)");
        }
        for (name, value) in &self.rows {
            let value = match &self.full_commit {
                Some(commit) if *name == "Commit" => commit,
                _ => value.as_ref(),
            };
            text.push_str(&format!("\n{name}: {value}"));
        }
        text
    }

    fn window_height(&self) -> Pixels {
        BASE_HEIGHT + ROW_HEIGHT * self.rows.len() as f32
    }
}

struct AboutWindow {
    ok_entry: NavigableEntry,
    changelog_entry: NavigableEntry,
    copy_entry: NavigableEntry,
    app_icon: Arc<Image>,
    details: Details,
    /// Set for a moment after copying.
    copied_task: Option<Task<()>>,
}

impl AboutWindow {
    fn new(details: Details, cx: &mut Context<Self>) -> Self {
        let icon = match ReleaseChannel::global(cx) {
            ReleaseChannel::Dev => include_bytes!("../../resources/app-icon-dev@2x.png").as_slice(),
            ReleaseChannel::Nightly => {
                include_bytes!("../../resources/app-icon-nightly@2x.png").as_slice()
            }
            ReleaseChannel::Preview => {
                include_bytes!("../../resources/app-icon-preview@2x.png").as_slice()
            }
            ReleaseChannel::Stable => include_bytes!("../../resources/app-icon@2x.png").as_slice(),
        };
        Self {
            ok_entry: NavigableEntry::focusable(cx),
            changelog_entry: NavigableEntry::focusable(cx),
            copy_entry: NavigableEntry::focusable(cx),
            app_icon: Arc::new(Image::from_bytes(ImageFormat::PNG, icon.to_vec())),
            details,
            copied_task: None,
        }
    }

    fn copy_details(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.details.to_copy()));
        self.copied_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_DURATION).await;
            this.update(cx, |this, cx| {
                this.copied_task = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn render_button(
        &self,
        id: &'static str,
        label: &'static str,
        icon: Option<Icon>,
        entry: &NavigableEntry,
        on_confirm: fn(&mut Self, &mut Window, &mut Context<Self>),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_focused = entry.focus_handle.contains_focused(window, cx);
        div()
            .flex_1()
            .rounded_md()
            // Not `ButtonStyle::Tinted`, which has another color than the accent in some themes.
            .when(is_focused, |this| {
                this.bg(cx.theme().colors().text_accent.opacity(0.15))
            })
            .track_focus(&entry.focus_handle)
            .on_action(
                cx.listener(move |this, _: &menu::Confirm, window, cx| {
                    on_confirm(this, window, cx)
                }),
            )
            .child(
                Button::new(id, label)
                    .full_width()
                    .start_icon(icon)
                    .size(ButtonSize::Medium)
                    .map(|this| {
                        if is_focused {
                            this.style(ButtonStyle::Transparent).color(Color::Accent)
                        } else {
                            this.style(ButtonStyle::OutlinedGhost)
                        }
                    })
                    .on_click(cx.listener(move |this, _, window, cx| on_confirm(this, window, cx))),
            )
    }
}

impl Render for AboutWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (copy_label, copy_icon, copy_color) = if self.copied_task.is_some() {
            ("Copied", IconName::Check, Color::Success)
        } else {
            ("Copy Details", IconName::Copy, Color::Accent)
        };
        let copy_icon = Icon::new(copy_icon).size(IconSize::Small).color(copy_color);
        let colors = cx.theme().colors().clone();
        let last_row = self.details.rows.len().saturating_sub(1);
        let rows =
            self.details
                .rows
                .iter()
                .enumerate()
                .map(|(ix, (name, value))| {
                    h_flex()
                        .h(ROW_HEIGHT)
                        .px_3()
                        .when(ix < last_row, |this| {
                            this.border_b_1().border_color(colors.border_variant)
                        })
                        .child(
                            div().w(px(92.)).flex_none().child(
                                Label::new(*name).size(LabelSize::Small).color(Color::Muted),
                            ),
                        )
                        .child(Label::new(value.clone()).size(LabelSize::Small))
                });

        let content = v_flex()
            .id("about-window")
            .font_ui(cx)
            .on_action(cx.listener(|_, _: &menu::Cancel, window, _| window.remove_window()))
            .size_full()
            .px_5()
            .pb_4()
            .pt_10()
            .justify_between()
            .bg(colors.editor_background)
            .text_color(colors.text)
            .child(
                v_flex()
                    .items_center()
                    .child(img(self.app_icon.clone()).size(px(76.)).flex_none())
                    .child(
                        div()
                            .mt_3()
                            .text_size(rems(1.375))
                            .line_height(rems(1.75))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Kade"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Label::new(format!("Version {}", self.details.version))
                                    .color(Color::Muted),
                            )
                            .when(self.details.is_development, |this| {
                                this.child(
                                    div()
                                        .px_2()
                                        .rounded_full()
                                        .bg(cx.theme().status().warning_background)
                                        .child(
                                            Label::new("Development")
                                                .size(LabelSize::XSmall)
                                                .color(Color::Warning),
                                        ),
                                )
                            }),
                    ),
            )
            .child(
                v_flex()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border_variant)
                    .bg(colors.panel_background)
                    .children(rows),
            )
            .child(
                h_flex()
                    .gap_2()
                    // Elsewhere, the window has no button to close it.
                    .when(!cfg!(target_os = "macos"), |this| {
                        this.child(self.render_button(
                            "ok",
                            "OK",
                            None,
                            &self.ok_entry,
                            |_, window, _| window.remove_window(),
                            window,
                            cx,
                        ))
                    })
                    .child(self.render_button(
                        "changelog",
                        "What’s New",
                        None,
                        &self.changelog_entry,
                        |_, _, cx| cx.open_url(CHANGELOG_URL),
                        window,
                        cx,
                    ))
                    .child(self.render_button(
                        "copy",
                        copy_label,
                        Some(copy_icon),
                        &self.copy_entry,
                        |this, _, cx| this.copy_details(cx),
                        window,
                        cx,
                    )),
            );
        let navigable = Navigable::new(content.into_any_element());
        let navigable = if cfg!(target_os = "macos") {
            navigable
        } else {
            navigable.entry(self.ok_entry.clone())
        };
        navigable
            .entry(self.changelog_entry.clone())
            .entry(self.copy_entry.clone())
    }
}

impl Focusable for AboutWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        if cfg!(target_os = "macos") {
            self.copy_entry.focus_handle.clone()
        } else {
            self.ok_entry.focus_handle.clone()
        }
    }
}

pub(super) fn open(cx: &mut App) {
    if let Some(existing) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<AboutWindow>())
    {
        existing
            .update(cx, |about_window, window, cx| {
                window.activate_window();
                about_window.focus_handle(cx).focus(window, cx);
            })
            .log_err();
        return;
    }
    if cx.has_global::<PendingAboutWindow>() {
        return;
    }
    cx.set_global(PendingAboutWindow);

    let details = Details::of_this_build(cx);
    let window_size = size(WIDTH, details.window_height());
    let display_id = cx.active_display().map(|display| display.id());
    let open_window = cx.open_window(
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("About Kade".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            window_bounds: Some(WindowBounds::centered(display_id, window_size, cx)),
            display_id,
            is_resizable: false,
            is_minimizable: false,
            kind: WindowKind::Floating,
            app_id: Some(ReleaseChannel::global(cx).app_id().to_owned()),
            ..Default::default()
        },
        |window, cx| {
            let about_window = cx.new(|cx| AboutWindow::new(details, cx));
            window.activate_window();
            about_window.focus_handle(cx).focus(window, cx);
            about_window
        },
    );
    cx.spawn(async move |cx| {
        let result = open_window.await;
        cx.update(|cx| {
            cx.remove_global::<PendingAboutWindow>();
        });
        result.map(|_| ())
    })
    .detach_and_log_err(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit() -> Option<AppCommitSha> {
        Some(AppCommitSha::new("64578e4b67aaaa".into()))
    }

    #[test]
    fn test_details_of_a_development_build() {
        let details = Details::new("0.5.0+\n", Some("13"), commit(), Some("08 Dec 2026"));
        assert_eq!(details.version, "0.5.0+");
        assert!(details.is_development);
        let zed = format!("Zed {ZED_VERSION}");
        assert_eq!(
            details.rows,
            [
                ("Build", "13 commits after 0.5.0".into()),
                ("Commit", "64578e4 · 8 Dec 2026".into()),
                ("Based on", zed.clone().into()),
            ]
        );
        let copied = details.to_copy();
        assert!(copied.starts_with("Kade 0.5.0+"));
        assert!(copied.ends_with(&format!(
            "\nBuild: 13 commits after 0.5.0\nCommit: 64578e4b67aaaa\nBased on: {zed}"
        )));
    }

    #[test]
    fn test_details_of_a_release_and_without_git() {
        let release = Details::new("0.6.0\n", Some("40"), commit(), None);
        assert_eq!(release.version, "0.6.0");
        assert!(!release.is_development);
        let names = |details: &Details| details.rows.iter().map(|row| row.0).collect::<Vec<_>>();
        assert_eq!(names(&release), ["Commit", "Based on"]);

        let without_git = Details::new("0.5.0+", None, None, None);
        assert!(without_git.is_development);
        assert_eq!(names(&without_git), ["Based on"]);
    }

    #[test]
    fn test_version_can_be_used_by_the_installer() {
        let release = KADE_VERSION.trim();
        let release = release.strip_suffix('+').unwrap_or(release);
        let parts = release
            .split('.')
            .map(str::parse::<u16>)
            .collect::<Vec<_>>();
        assert!(
            parts.len() == 3 && parts.iter().all(Result::is_ok),
            "{release}"
        );
    }
}
