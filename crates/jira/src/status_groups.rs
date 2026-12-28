//! The statuses that issues are grouped by, in the order that the user chose.

use crate::client::{Status, StatusCategory};
use collections::HashMap;
use db::kvp::KeyValueStore;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Global, Render, SharedString, Subscription, Task, Window,
};
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use serde::{Deserialize, Serialize};
use ui::{Divider, Indicator, Tooltip, prelude::*};
use util::ResultExt as _;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusGroup {
    pub name: SharedString,
    pub category: StatusCategory,
    #[serde(default)]
    pub is_hidden: bool,
}

impl StatusGroup {
    pub fn contains(&self, status: &Status) -> bool {
        is_same_status(&self.name, &status.name)
    }
}

/// Projects have statuses of their own, which often differ only in capitals.
fn is_same_status(name: &str, other: &str) -> bool {
    name.to_lowercase() == other.to_lowercase()
}

pub fn category_color(category: StatusCategory) -> Color {
    match category {
        StatusCategory::InProgress => Color::Accent,
        StatusCategory::ToDo => Color::Muted,
        StatusCategory::Done => Color::Success,
    }
}

fn category_rank(category: StatusCategory) -> usize {
    match category {
        StatusCategory::InProgress => 0,
        StatusCategory::ToDo => 1,
        StatusCategory::Done => 2,
    }
}

/// Puts each new status after the others of its category, without moving any. Returns
/// whether there were new ones.
pub fn add_missing<'a>(
    groups: &mut Vec<StatusGroup>,
    statuses: impl IntoIterator<Item = &'a Status>,
) -> bool {
    let mut missing: Vec<StatusGroup> = Vec::new();
    for status in statuses {
        if !groups
            .iter()
            .chain(&missing)
            .any(|group| group.contains(status))
        {
            missing.push(StatusGroup {
                name: status.name.clone(),
                category: status.category,
                is_hidden: false,
            });
        }
    }
    missing.sort_by_cached_key(|group| group.name.to_lowercase());
    let has_missing = !missing.is_empty();
    for group in missing {
        let rank = category_rank(group.category);
        let index = groups
            .iter()
            .rposition(|other| other.category == group.category)
            .map(|index| index + 1)
            .or_else(|| {
                groups
                    .iter()
                    .rposition(|other| category_rank(other.category) < rank)
                    .map(|index| index + 1)
            })
            .unwrap_or(0);
        groups.insert(index, group);
    }
    has_missing
}

/// Moves a status to the place of another one, which makes room for it.
fn move_group(groups: &mut Vec<StatusGroup>, name: &str, target: &str) {
    let position = |name: &str| groups.iter().position(|group| group.name == name);
    if let (Some(from), Some(to)) = (position(name), position(target)) {
        let group = groups.remove(from);
        groups.insert(to, group);
    }
}

/// The groups of each site. All windows share them.
#[derive(Default)]
pub struct StatusGroups {
    by_site: HashMap<SharedString, Vec<StatusGroup>>,
    pending_save: Option<Task<()>>,
}

struct GlobalStatusGroups(Entity<StatusGroups>);

impl Global for GlobalStatusGroups {}

fn database_key(site: &str) -> String {
    format!("JiraStatusGroups-{site}")
}

impl StatusGroups {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(groups) = cx.try_global::<GlobalStatusGroups>() {
            return groups.0.clone();
        }
        let groups = cx.new(|_| Self::default());
        cx.set_global(GlobalStatusGroups(groups.clone()));
        groups
    }

    pub fn get(&self, site: &str) -> &[StatusGroup] {
        self.by_site.get(site).map_or(&[], Vec::as_slice)
    }

    /// The order is only saved once the user changes it, so that until then it follows
    /// the statuses that are in use.
    pub fn add_missing<'a>(
        &mut self,
        site: &SharedString,
        statuses: impl IntoIterator<Item = &'a Status>,
        cx: &mut Context<Self>,
    ) {
        let groups = self.by_site.entry(site.clone()).or_insert_with(|| {
            KeyValueStore::global(cx)
                .read_kvp(&database_key(site))
                .log_err()
                .flatten()
                .and_then(|groups| serde_json::from_str(&groups).log_err())
                .unwrap_or_default()
        });
        if add_missing(groups, statuses) {
            cx.notify();
        }
    }

    fn change(
        &mut self,
        site: &SharedString,
        change: impl FnOnce(&mut Vec<StatusGroup>),
        cx: &mut Context<Self>,
    ) {
        let Some(groups) = self.by_site.get_mut(site) else {
            return;
        };
        change(groups);
        cx.notify();
        let Some(groups) = serde_json::to_string(groups).log_err() else {
            return;
        };
        let database = KeyValueStore::global(cx);
        let key = database_key(site);
        let previous_save = self.pending_save.take();
        self.pending_save = Some(cx.background_spawn(async move {
            if let Some(previous_save) = previous_save {
                previous_save.await;
            }
            database.write_kvp(key, groups).await.log_err();
        }));
    }
}

#[derive(Clone)]
struct DraggedStatus {
    name: SharedString,
    index: usize,
}

impl Render for DraggedStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .elevation_2(cx)
            .px_2()
            .py_1()
            .child(Label::new(self.name.clone()).size(LabelSize::Small))
    }
}

/// Changes the order of the statuses, and which of them are listed.
pub struct StatusMenu {
    site: SharedString,
    groups: Entity<StatusGroups>,
    selected_index: Option<usize>,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl StatusMenu {
    pub fn new(site: SharedString, cx: &mut Context<Self>) -> Self {
        let groups = StatusGroups::global(cx);
        Self {
            site,
            selected_index: None,
            focus_handle: cx.focus_handle(),
            _subscription: cx.observe(&groups, |_, _, cx| cx.notify()),
            groups,
        }
    }

    fn change(&self, change: impl FnOnce(&mut Vec<StatusGroup>), cx: &mut Context<Self>) {
        self.groups
            .update(cx, |groups, cx| groups.change(&self.site, change, cx));
    }

    fn toggle_hidden(&self, name: &str, cx: &mut Context<Self>) {
        self.change(
            |groups| {
                if let Some(group) = groups.iter_mut().find(|group| group.name == name) {
                    group.is_hidden = !group.is_hidden;
                }
            },
            cx,
        );
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        let count = self.groups.read(cx).get(&self.site).len();
        self.selected_index = count.checked_sub(1).map(|last| index.min(last));
        cx.notify();
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .selected_index
            .and_then(|index| self.groups.read(cx).get(&self.site).get(index))
            .map(|group| group.name.clone());
        if let Some(name) = name {
            self.toggle_hidden(&name, cx);
        }
    }

    fn render_group(
        &self,
        index: usize,
        group: &StatusGroup,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let drop_target_border = colors.drop_target_border;
        let name = group.name.clone();
        let (icon, tooltip) = if group.is_hidden {
            (IconName::EyeOff, "Show")
        } else {
            (IconName::Eye, "Hide")
        };
        h_flex()
            .id(("jira-status", index))
            .w_full()
            .px_1()
            .gap_2()
            .rounded_sm()
            // Always there, so that rows don't move when the line shows.
            .border_y_2()
            .border_color(gpui::transparent_black())
            .cursor_grab()
            .hover(|style| style.bg(colors.ghost_element_hover))
            .when(self.selected_index == Some(index), |this| {
                this.bg(colors.ghost_element_selected)
            })
            .child(
                Icon::new(IconName::Menu)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(Indicator::dot().color(category_color(group.category)))
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(name.clone())
                        .size(LabelSize::Small)
                        .when(group.is_hidden, |label| label.color(Color::Disabled))
                        .truncate(),
                ),
            )
            .child(
                IconButton::new(("jira-status-visibility", index), icon)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text(tooltip))
                    .on_click(cx.listener({
                        let name = name.clone();
                        move |this, _, _, cx| this.toggle_hidden(&name, cx)
                    })),
            )
            .on_drag(
                DraggedStatus {
                    name: name.clone(),
                    index,
                },
                |dragged, _, _, cx| cx.new(|_| dragged.clone()),
            )
            .drag_over::<DraggedStatus>(move |style, dragged, _, _| {
                let style = style.border_color(drop_target_border);
                if index < dragged.index {
                    style.border_b_0().pb_0p5()
                } else if index > dragged.index {
                    style.border_t_0().pt_0p5()
                } else {
                    style.border_color(gpui::transparent_black())
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedStatus, _, cx| {
                this.selected_index = None;
                this.change(|groups| move_group(groups, &dragged.name, &name), cx);
            }))
    }
}

impl EventEmitter<DismissEvent> for StatusMenu {}

impl Focusable for StatusMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for StatusMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let groups = self.groups.read(cx).get(&self.site).to_vec();
        v_flex()
            .key_context("menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select(this.selected_index.map_or(0, |index| index + 1), cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| {
                this.select(
                    this.selected_index
                        .map_or(usize::MAX, |index| index.saturating_sub(1)),
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.select(0, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.select(usize::MAX, cx)))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .occlude()
            .elevation_2(cx)
            .w(px(250.))
            .p_1()
            .gap_1()
            .child(
                h_flex()
                    .pl_1()
                    .justify_between()
                    .child(
                        Label::new("Order of statuses")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Button::new("reset-jira-statuses", "Reset")
                            .label_size(LabelSize::Small)
                            .color(Color::Muted)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selected_index = None;
                                this.change(Vec::clear, cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("jira-statuses")
                    .max_h(window.viewport_size().height * 0.6)
                    .overflow_y_scroll()
                    .children(
                        groups
                            .iter()
                            .enumerate()
                            .map(|(index, group)| self.render_group(index, group, cx)),
                    ),
            )
            .child(Divider::horizontal())
            .child(
                div().px_1().pb_0p5().child(
                    Label::new(if groups.is_empty() {
                        "Statuses are listed here once there are issues."
                    } else {
                        "Drag to reorder. The eye hides a status."
                    })
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(name: &str, category: StatusCategory) -> Status {
        Status {
            name: name.to_string().into(),
            category,
        }
    }

    fn names(groups: &[StatusGroup]) -> Vec<&str> {
        groups.iter().map(|group| group.name.as_ref()).collect()
    }

    #[test]
    fn test_new_statuses_do_not_move_the_others() {
        let mut groups = Vec::new();
        assert!(add_missing(
            &mut groups,
            &[
                status("Done", StatusCategory::Done),
                status("Ready for QA", StatusCategory::InProgress),
                status("ready for qa", StatusCategory::InProgress),
                status("In Progress", StatusCategory::InProgress),
            ]
        ));
        assert_eq!(names(&groups), ["In Progress", "Ready for QA", "Done"]);

        move_group(&mut groups, "Done", "In Progress");
        assert_eq!(names(&groups), ["Done", "In Progress", "Ready for QA"]);
        let new = [
            status("To Do", StatusCategory::ToDo),
            status("In QA", StatusCategory::InProgress),
        ];
        assert!(add_missing(&mut groups, &new));
        assert_eq!(
            names(&groups),
            ["Done", "In Progress", "Ready for QA", "In QA", "To Do"]
        );
        assert!(!add_missing(&mut groups, &new));
    }

    #[test]
    fn test_moving_a_status_takes_the_place_of_the_target() {
        let mut groups = Vec::new();
        add_missing(
            &mut groups,
            &["A", "B", "C", "D"].map(|name| status(name, StatusCategory::ToDo)),
        );
        move_group(&mut groups, "A", "C");
        assert_eq!(names(&groups), ["B", "C", "A", "D"]);
        move_group(&mut groups, "D", "B");
        assert_eq!(names(&groups), ["D", "B", "C", "A"]);
        move_group(&mut groups, "D", "Missing");
        assert_eq!(names(&groups), ["D", "B", "C", "A"]);
    }

    #[gpui::test]
    async fn test_the_order_is_saved(cx: &mut gpui::TestAppContext) {
        let site = SharedString::from("https://saved-order.atlassian.net");
        let statuses = ["A", "B"].map(|name| status(name, StatusCategory::ToDo));
        let groups = cx.new(|_| StatusGroups::default());
        groups.update(cx, |groups, cx| {
            groups.add_missing(&site, &statuses, cx);
            groups.change(
                &site,
                |groups| {
                    move_group(groups, "B", "A");
                    if let Some(group) = groups.first_mut() {
                        group.is_hidden = true;
                    }
                },
                cx,
            );
        });
        let saved = groups
            .update(cx, |groups, _| groups.pending_save.take())
            .expect("the change should be saved");
        saved.await;

        let reopened = cx.new(|_| StatusGroups::default());
        reopened.update(cx, |groups, cx| groups.add_missing(&site, &statuses, cx));
        reopened.read_with(cx, |groups, _| {
            let groups = groups.get(&site);
            assert_eq!(names(groups), ["B", "A"]);
            assert_eq!(groups.first().map(|group| group.is_hidden), Some(true));
        });
    }
}
