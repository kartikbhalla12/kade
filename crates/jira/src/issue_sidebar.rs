//! The details next to an issue, and the menus and inputs that change them.

use crate::{
    client::{Choice, Field, FieldKind, FieldValue, Issue, JiraClient, User},
    issue_view::{
        EditTarget, IssueView, SIDEBAR_WIDTH, field_control_id, muted, person_avatar, small_icon,
    },
};
use editor::{Editor, EditorEvent};
use gpui::{
    Anchor, AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Render, ScrollStrategy, SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity,
    Window, uniform_list,
};
use pull_requests::comment_ui::{CommentEditorEvent, open_web_url};
use std::{ops::Range, time::Duration};
use time::{Date, Month};
use ui::{ButtonLike, Chip, PopoverMenu, TintColor, Tooltip, prelude::*};
use util::ResultExt as _;

const SEARCH_DELAY: Duration = Duration::from_millis(250);
const DETAILS_COLUMN_WIDTH: Rems = rems(15.);
const MENU_ROW_HEIGHT: Pixels = px(28.);
const MAX_VISIBLE_MENU_ROWS: usize = 10;

impl IssueView {
    pub(crate) fn render_sidebar(&self, issue: &Issue, cx: &mut Context<Self>) -> AnyElement {
        let fields = issue
            .fields
            .iter()
            .map(|field| self.render_field(issue, field, cx))
            .collect::<Vec<_>>();
        v_flex()
            .id("issue-sidebar")
            .w(SIDEBAR_WIDTH)
            .max_w_full()
            .h_full()
            .flex_none()
            .p_3()
            .gap_2()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(cx.theme().colors().border)
            .child(
                Label::new("Details")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .children(fields)
            .into_any_element()
    }

    /// The fields below the description, next to each other as far as they fit.
    pub(crate) fn render_details(&self, issue: &Issue, cx: &mut Context<Self>) -> AnyElement {
        let fields = issue
            .fields
            .iter()
            .map(|field| {
                div()
                    .flex_1()
                    .min_w(DETAILS_COLUMN_WIDTH)
                    .child(self.render_field(issue, field, cx))
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .gap_2()
            .child(Label::new("Details").weight(gpui::FontWeight::SEMIBOLD))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_start()
                    .gap_x_4()
                    .gap_y_2()
                    .children(fields),
            )
            .into_any_element()
    }

    fn render_field(&self, issue: &Issue, field: &Field, cx: &mut Context<Self>) -> AnyElement {
        let target = EditTarget::Field(field.id.clone());
        if let Some(edit) = self.render_edit(&target, cx) {
            return v_flex()
                .gap_1()
                .child(muted(field.name.clone()))
                .child(edit)
                .into_any_element();
        }

        let value = render_value(field, cx);
        let control_id = field_control_id(&field.id);
        let is_running = self.running.is_some();
        let control = match &field.kind {
            FieldKind::Other => {
                let url = self.client.issue_url(&self.key);
                div()
                    .id(control_id)
                    .px_1()
                    .cursor_pointer()
                    .tooltip(Tooltip::text("Edit in Jira"))
                    .on_click(move |_, _, cx| open_web_url(&url, cx))
                    .child(value)
                    .into_any_element()
            }
            _ if !field.can_edit => div().px_1().child(value).into_any_element(),
            FieldKind::Text | FieldKind::Number | FieldKind::Date => {
                field_button(control_id, value)
                    .disabled(is_running)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_edit(target.clone(), window, cx)
                    }))
                    .into_any_element()
            }
            FieldKind::User
            | FieldKind::Choice(_)
            | FieldKind::Choices(_)
            | FieldKind::Labels
            | FieldKind::Sprint => {
                let is_saving = self.running.as_ref() == Some(&control_id);
                let view = cx.weak_entity();
                let project = issue.project.key.clone();
                let field = field.clone();
                PopoverMenu::new(SharedString::from(format!("menu-{control_id}")))
                    .full_width(true)
                    .anchor(Anchor::TopRight)
                    .menu(move |window, cx| {
                        let view = view.upgrade()?;
                        let project = project.clone();
                        let field = field.clone();
                        Some(cx.new(|cx| FieldMenu::new(&view, project, field, window, cx)))
                    })
                    .trigger(
                        field_button(control_id, value)
                            .disabled(is_running)
                            .when(is_saving, |this| this.child(muted("Saving…").flex_none())),
                    )
                    .into_any_element()
            }
        };
        h_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(
                div()
                    .w(rems(6.5))
                    .flex_none()
                    .child(muted(field.name.clone()).line_clamp(2)),
            )
            .child(v_flex().flex_1().min_w_0().child(control))
            .into_any_element()
    }
}

fn field_button(id: SharedString, value: AnyElement) -> ButtonLike {
    ButtonLike::new(id)
        .auto_height()
        .child(div().flex_1().min_w_0().child(value))
}

fn render_value(field: &Field, cx: &App) -> AnyElement {
    let text = |text: SharedString| {
        Label::new(text)
            .size(LabelSize::Small)
            .line_clamp(6)
            .into_any_element()
    };
    let chips = |names: Vec<SharedString>| {
        h_flex()
            .flex_wrap()
            .gap_1()
            .children(names.into_iter().map(|name| Chip::new(name).truncate()))
            .into_any_element()
    };
    match &field.value {
        value if is_empty(value) => muted(empty_label(field)).into_any_element(),
        FieldValue::User(user) => h_flex()
            .gap_1p5()
            .child(person_avatar(user, cx))
            .child(
                div().min_w_0().child(
                    Label::new(user.name.clone())
                        .size(LabelSize::Small)
                        .truncate(),
                ),
            )
            .into_any_element(),
        FieldValue::Choices(choices) => {
            chips(choices.iter().map(|choice| choice.name.clone()).collect())
        }
        FieldValue::Labels(labels) => chips(labels.clone()),
        value => text(field_text(value)),
    }
}

fn empty_label(field: &Field) -> &'static str {
    if field.id.as_str() == "assignee" {
        "Unassigned"
    } else {
        "None"
    }
}

fn is_empty(value: &FieldValue) -> bool {
    match value {
        FieldValue::Empty => true,
        FieldValue::Text(text) | FieldValue::Date(text) => text.trim().is_empty(),
        FieldValue::Choices(choices) => choices.is_empty(),
        FieldValue::Labels(labels) => labels.is_empty(),
        FieldValue::Number(_) | FieldValue::User(_) | FieldValue::Choice(_) => false,
    }
}

pub(crate) fn field_text(value: &FieldValue) -> SharedString {
    match value {
        FieldValue::Empty => SharedString::default(),
        FieldValue::Text(text) | FieldValue::Date(text) => text.clone(),
        FieldValue::Number(number) => number.to_string().into(),
        FieldValue::User(user) => user.name.clone(),
        FieldValue::Choice(choice) => choice.name.clone(),
        FieldValue::Choices(choices) => choices
            .iter()
            .map(|choice| choice.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
            .into(),
        FieldValue::Labels(labels) => labels.join(", ").into(),
    }
}

/// Fails with what to tell the user.
pub(crate) fn parse_field_value(field: &Field, text: &str) -> Result<FieldValue, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return if field.is_required {
            Err("This can't be empty")
        } else {
            Ok(FieldValue::Empty)
        };
    }
    match &field.kind {
        FieldKind::Text => Ok(FieldValue::Text(text.to_string().into())),
        FieldKind::Number => text
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .map(FieldValue::Number)
            .ok_or("Enter a number, such as 3 or 0.5"),
        FieldKind::Date => parse_date(text)
            .map(FieldValue::Date)
            .ok_or("Enter a date that exists, such as 2026-12-31"),
        FieldKind::User
        | FieldKind::Choice(_)
        | FieldKind::Choices(_)
        | FieldKind::Labels
        | FieldKind::Sprint
        | FieldKind::Other => Err("This can't be typed in"),
    }
}

fn parse_date(text: &str) -> Option<SharedString> {
    let mut parts = text.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    let is_date = parts.next().is_none()
        && year.len() == 4
        && [year, month, day]
            .iter()
            .all(|part| part.chars().all(|character| character.is_ascii_digit()));
    if !is_date {
        return None;
    }
    let month = Month::try_from(month.parse::<u8>().ok()?).ok()?;
    let date = Date::from_calendar_date(year.parse().ok()?, month, day.parse().ok()?).ok()?;
    Some(
        format!(
            "{:04}-{:02}-{:02}",
            date.year(),
            u8::from(date.month()),
            date.day()
        )
        .into(),
    )
}

/// Applies what the user changed to what is in Jira now, so that saving keeps
/// what others added or removed in the meantime.
fn merge_selection<T: Clone + PartialEq>(original: &[T], selected: &[T], current: &[T]) -> Vec<T> {
    let kept = current
        .iter()
        .filter(|item| selected.contains(item) || !original.contains(item));
    let added = selected
        .iter()
        .filter(|item| !original.contains(item) && !current.contains(item));
    kept.chain(added).cloned().collect()
}

/// An input of one line. Enter saves it.
pub(crate) struct LineEditor {
    editor: Entity<Editor>,
}

impl EventEmitter<CommentEditorEvent> for LineEditor {}

impl LineEditor {
    pub(crate) fn new(
        placeholder: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            if !text.is_empty() {
                editor.set_text(text, window, cx);
            }
            editor
        });
        Self { editor }
    }

    /// Without surrounding whitespace.
    pub(crate) fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx).trim().to_string()
    }

    /// While a request is running.
    pub(crate) fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_read_only(read_only);
            cx.notify();
        });
    }
}

impl Focusable for LineEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for LineEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().editor_background)
            .on_action(cx.listener(|_, _: &menu::Confirm, _, cx| {
                cx.emit(CommentEditorEvent::Submit);
            }))
            .on_action(cx.listener(|_, _: &menu::SecondaryConfirm, _, cx| {
                cx.emit(CommentEditorEvent::Submit);
            }))
            .on_action(cx.listener(|_, _: &editor::actions::Cancel, _, cx| {
                cx.emit(CommentEditorEvent::Cancel);
            }))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| {
                cx.emit(CommentEditorEvent::Cancel);
            }))
            .child(self.editor.clone())
    }
}

#[derive(Clone, Debug, PartialEq)]
enum MenuItem {
    Empty,
    /// The user of Kade, listed first to save typing a name.
    Me(User),
    User(User),
    Choice(Choice),
    Label(SharedString),
}

impl MenuItem {
    fn into_value(self) -> FieldValue {
        match self {
            Self::Empty => FieldValue::Empty,
            Self::Me(user) | Self::User(user) => FieldValue::User(user),
            Self::Choice(choice) => FieldValue::Choice(choice),
            Self::Label(label) => FieldValue::Labels(vec![label]),
        }
    }
}

/// The items that the value consists of.
fn selected_items(value: &FieldValue) -> Vec<MenuItem> {
    match value {
        FieldValue::User(user) => vec![MenuItem::User(user.clone())],
        FieldValue::Choice(choice) => vec![MenuItem::Choice(choice.clone())],
        FieldValue::Choices(choices) => choices.iter().cloned().map(MenuItem::Choice).collect(),
        FieldValue::Labels(labels) => labels.iter().cloned().map(MenuItem::Label).collect(),
        FieldValue::Empty | FieldValue::Text(_) | FieldValue::Number(_) | FieldValue::Date(_) => {
            Vec::new()
        }
    }
}

/// The value of a field that can have several items.
fn value_of_items(kind: &FieldKind, items: Vec<MenuItem>) -> FieldValue {
    if matches!(kind, FieldKind::Labels) {
        FieldValue::Labels(
            items
                .into_iter()
                .filter_map(|item| match item {
                    MenuItem::Label(label) => Some(label),
                    _ => None,
                })
                .collect(),
        )
    } else {
        FieldValue::Choices(
            items
                .into_iter()
                .filter_map(|item| match item {
                    MenuItem::Choice(choice) => Some(choice),
                    _ => None,
                })
                .collect(),
        )
    }
}

fn choices_matching(choices: &[Choice], text: &str) -> Vec<MenuItem> {
    let text = text.to_lowercase();
    choices
        .iter()
        .filter(|choice| choice.name.to_lowercase().contains(&text))
        .cloned()
        .map(MenuItem::Choice)
        .collect()
}

/// What the menu of a field lists for the text in its search box. `loaded` has
/// the results for that text, or all sprints.
fn menu_items(
    field: &Field,
    text: &str,
    me: &User,
    loaded: &[MenuItem],
    selected: &[MenuItem],
) -> Vec<MenuItem> {
    let mut items = Vec::new();
    let is_multiple = matches!(field.kind, FieldKind::Choices(_) | FieldKind::Labels);
    if text.is_empty() && !is_multiple && !field.is_required {
        items.push(MenuItem::Empty);
    }
    match &field.kind {
        FieldKind::Choice(choices) | FieldKind::Choices(choices) => {
            items.extend(choices_matching(choices, text));
        }
        FieldKind::Sprint => {
            let sprints = loaded
                .iter()
                .filter_map(|item| match item {
                    MenuItem::Choice(choice) => Some(choice.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            items.extend(choices_matching(&sprints, text));
        }
        FieldKind::User => {
            let is_listing_me = text.is_empty();
            if is_listing_me {
                items.push(MenuItem::Me(me.clone()));
            }
            items.extend(
                loaded
                    .iter()
                    .filter(|item| {
                        !(is_listing_me
                            && matches!(item, MenuItem::User(user) if user.account_id == me.account_id))
                    })
                    .cloned(),
            );
        }
        FieldKind::Labels => {
            if text.is_empty() {
                items.extend(selected.iter().cloned());
            } else {
                let typed = MenuItem::Label(text.to_string().into());
                // Jira refuses labels with spaces.
                if !text.contains(char::is_whitespace) && !loaded.contains(&typed) {
                    items.push(typed);
                }
            }
            for item in loaded {
                if !items.contains(item) {
                    items.push(item.clone());
                }
            }
        }
        FieldKind::Text | FieldKind::Number | FieldKind::Date | FieldKind::Other => {}
    }
    items
}

/// The popover that changes a field by picking from a list.
struct FieldMenu {
    view: WeakEntity<IssueView>,
    client: JiraClient,
    key: SharedString,
    project: SharedString,
    field: Field,
    search: Entity<Editor>,
    /// What Jira returned, for the kinds of fields that ask it.
    loaded: Vec<MenuItem>,
    items: Vec<MenuItem>,
    /// Several can be selected for some fields. Those are saved with a button.
    selected: Vec<MenuItem>,
    highlighted: usize,
    has_moved_highlight: bool,
    is_loading: bool,
    load_error: Option<SharedString>,
    /// Whether an error of the tab is about this menu.
    tried_to_save: bool,
    scroll_handle: UniformListScrollHandle,
    load_task: Task<()>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<DismissEvent> for FieldMenu {}

impl Focusable for FieldMenu {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl FieldMenu {
    fn new(
        view: &Entity<IssueView>,
        project: SharedString,
        field: Field,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = match field.kind {
            FieldKind::User => "Search people…",
            FieldKind::Labels => "Search or add a label…",
            _ => "Search…",
        };
        let search = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            editor
        });
        let subscriptions = [
            cx.subscribe(&search, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.search_changed(cx);
                }
            }),
            cx.observe(view, |_, _, cx| cx.notify()),
        ];
        let (client, key) = {
            let view = view.read(cx);
            (view.client.clone(), view.key.clone())
        };
        let mut this = Self {
            view: view.downgrade(),
            client,
            key,
            project,
            selected: selected_items(&field.value),
            field,
            search,
            loaded: Vec::new(),
            items: Vec::new(),
            highlighted: 0,
            has_moved_highlight: false,
            is_loading: false,
            load_error: None,
            tried_to_save: false,
            scroll_handle: UniformListScrollHandle::new(),
            load_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.load(Duration::ZERO, cx);
        this.update_items(cx);
        this
    }

    fn is_multiple(&self) -> bool {
        matches!(self.field.kind, FieldKind::Choices(_) | FieldKind::Labels)
    }

    fn search_text(&self, cx: &App) -> String {
        self.search.read(cx).text(cx).trim().to_string()
    }

    fn search_changed(&mut self, cx: &mut Context<Self>) {
        self.highlighted = 0;
        self.has_moved_highlight = false;
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        if matches!(self.field.kind, FieldKind::User | FieldKind::Labels) {
            self.load(SEARCH_DELAY, cx);
        }
        self.update_items(cx);
    }

    fn update_items(&mut self, cx: &mut Context<Self>) {
        self.items = menu_items(
            &self.field,
            &self.search_text(cx),
            self.client.user(),
            &self.loaded,
            &self.selected,
        );
        self.highlighted = if self.is_untouched(cx) {
            self.items
                .iter()
                .position(|item| self.is_selected(item))
                .unwrap_or_default()
        } else {
            self.highlighted.min(self.items.len().saturating_sub(1))
        };
        cx.notify();
    }

    fn is_untouched(&self, cx: &App) -> bool {
        !self.has_moved_highlight && self.search_text(cx).is_empty()
    }

    /// Replaces a search that is already waiting or running.
    fn load(&mut self, delay: Duration, cx: &mut Context<Self>) {
        if !matches!(
            self.field.kind,
            FieldKind::User | FieldKind::Labels | FieldKind::Sprint
        ) {
            return;
        }
        self.is_loading = true;
        self.load_error = None;
        let client = self.client.clone();
        let key = self.key.clone();
        let project = self.project.clone();
        let field_id = self.field.id.clone();
        let kind = self.field.kind.clone();
        let text = self.search_text(cx);
        self.load_task = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let result = cx
                .background_spawn(async move {
                    let items = match kind {
                        FieldKind::User => client
                            .find_users(&key, &field_id, &text)
                            .await?
                            .into_iter()
                            .map(MenuItem::User)
                            .collect::<Vec<_>>(),
                        FieldKind::Labels => client
                            .find_labels(&text)
                            .await?
                            .into_iter()
                            .map(MenuItem::Label)
                            .collect(),
                        FieldKind::Sprint => client
                            .sprints(&project)
                            .await?
                            .into_iter()
                            .map(MenuItem::Choice)
                            .collect(),
                        _ => Vec::new(),
                    };
                    anyhow::Ok(items)
                })
                .await;
            this.update(cx, |this, cx| {
                this.is_loading = false;
                match result {
                    Ok(items) => this.loaded = items,
                    Err(error) => {
                        this.loaded.clear();
                        this.load_error = Some(format!("{error:#}").into());
                    }
                }
                this.update_items(cx);
            })
            .ok();
        });
        cx.notify();
    }

    fn move_highlight(&mut self, offset: isize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        self.has_moved_highlight = true;
        let count = self.items.len() as isize;
        self.highlighted = (self.highlighted as isize + offset).rem_euclid(count) as usize;
        self.scroll_handle
            .scroll_to_item(self.highlighted, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Pressing enter right after opening the menu must not clear the field.
        if self.is_untouched(cx) && !self.is_multiple() {
            cx.emit(DismissEvent);
            return;
        }
        // The list still belongs to the text before the last key.
        let is_outdated = self.is_loading && self.field.kind == FieldKind::User;
        if !is_outdated {
            self.pick(self.highlighted, window, cx);
        }
    }

    fn pick(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(index).cloned() else {
            return;
        };
        if self.is_multiple() {
            // Not rebuilding the list keeps what was just clicked in its place.
            match self.selected.iter().position(|selected| selected == &item) {
                Some(position) => {
                    self.selected.remove(position);
                }
                None => self.selected.push(item),
            }
            self.highlighted = index;
            cx.notify();
            return;
        }
        if !self.is_selected(&item) {
            let field_id = self.field.id.clone();
            let value = item.into_value();
            self.view
                .update(cx, |view, cx| {
                    view.set_field(field_id, move |_| value, false, |_, _| {}, window, cx);
                })
                .log_err();
        }
        cx.emit(DismissEvent);
    }

    /// Stays open until it is saved, so that a failure doesn't lose the selection.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_multiple() || self.selection_problem().is_some() {
            return;
        }
        let original = selected_items(&self.field.value);
        let selected = self.selected.clone();
        if original == selected {
            cx.emit(DismissEvent);
            return;
        }
        self.tried_to_save = true;
        let field_id = self.field.id.clone();
        let menu = cx.weak_entity();
        self.view
            .update(cx, |view, cx| {
                view.set_field(
                    field_id,
                    move |field| {
                        let current = selected_items(&field.value);
                        value_of_items(&field.kind, merge_selection(&original, &selected, &current))
                    },
                    true,
                    move |_, cx| {
                        // It may have been closed in the meantime.
                        menu.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
                    },
                    window,
                    cx,
                );
            })
            .log_err();
    }

    fn selection_problem(&self) -> Option<&'static str> {
        (self.field.is_required && self.selected.is_empty()).then_some("Select at least one")
    }

    fn is_selected(&self, item: &MenuItem) -> bool {
        match item {
            MenuItem::Empty => is_empty(&self.field.value),
            // Names and pictures can differ between two answers of Jira.
            MenuItem::Me(user) | MenuItem::User(user) => self.selected.iter().any(|selected| {
                matches!(selected, MenuItem::User(selected) if selected.account_id == user.account_id)
            }),
            MenuItem::Choice(choice) => self.selected.iter().any(
                |selected| matches!(selected, MenuItem::Choice(selected) if selected.id == choice.id),
            ),
            MenuItem::Label(_) => self.selected.contains(item),
        }
    }

    fn item_label(&self, item: &MenuItem) -> SharedString {
        match item {
            MenuItem::Empty => empty_label(&self.field).into(),
            MenuItem::Me(_) if self.field.id.as_str() == "assignee" => "Assign to me".into(),
            MenuItem::Me(user) => format!("{} (me)", user.name).into(),
            MenuItem::User(user) => user.name.clone(),
            MenuItem::Choice(choice) => choice.name.clone(),
            MenuItem::Label(label) => {
                let is_known = self.loaded.contains(item)
                    || self.selected.contains(item)
                    || selected_items(&self.field.value).contains(item);
                if is_known {
                    label.clone()
                } else {
                    format!("Add \"{label}\"").into()
                }
            }
        }
    }

    fn render_items(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let start = range.start;
        self.items
            .get(range)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(offset, item)| {
                let index = start + offset;
                h_flex()
                    .id(index)
                    .w_full()
                    .h(MENU_ROW_HEIGHT)
                    .px_2()
                    .gap_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(index == self.highlighted, |this| {
                        this.bg(cx.theme().colors().element_selected)
                    })
                    .hover(|style| style.bg(cx.theme().colors().element_hover))
                    .when_some(
                        match item {
                            MenuItem::Me(user) | MenuItem::User(user) => Some(user),
                            _ => None,
                        },
                        |this, user| this.child(person_avatar(user, cx)),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(self.item_label(item))
                                .size(LabelSize::Small)
                                .truncate(),
                        ),
                    )
                    .when(self.is_selected(item), |this| {
                        this.child(small_icon(IconName::Check).color(Color::Accent))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(index, window, cx)))
                    .into_any_element()
            })
            .collect()
    }

    /// What to say below the list, if anything.
    fn hint(&self, cx: &App) -> Option<&'static str> {
        if self.is_loading {
            Some("Loading…")
        } else if self.field.kind == FieldKind::Labels
            && self.search_text(cx).contains(char::is_whitespace)
        {
            Some("Labels can't contain spaces")
        } else if self.items.is_empty() && self.load_error.is_none() {
            Some("Nothing found")
        } else {
            None
        }
    }
}

impl Render for FieldMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (is_running, save_error) = self
            .view
            .read_with(cx, |view, _| {
                (view.running.is_some(), view.action_error.clone())
            })
            .unwrap_or_default();
        let save_error = save_error.filter(|_| self.tried_to_save);
        let row_count = self.items.len();
        let list_height = MENU_ROW_HEIGHT * row_count.min(MAX_VISIBLE_MENU_ROWS) as f32;
        let problem = self.selection_problem();
        v_flex()
            .key_context("JiraFieldMenu")
            .w(rems(18.))
            .p_2()
            .gap_2()
            .elevation_2(cx)
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_highlight(1, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_highlight(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| this.save(window, cx)),
            )
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|_, _: &editor::actions::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().editor_background)
                    .child(self.search.clone()),
            )
            .when(row_count > 0, |this| {
                this.child(
                    uniform_list(
                        "field-menu-items",
                        row_count,
                        cx.processor(Self::render_items),
                    )
                    .w_full()
                    .h(list_height)
                    .track_scroll(&self.scroll_handle),
                )
            })
            .children(self.hint(cx).map(muted))
            .when_some(self.load_error.clone(), |this, error| {
                this.child(error_label(error)).child(
                    Button::new("retry", "Try Again")
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| this.load(Duration::ZERO, cx))),
                )
            })
            .children(save_error.map(error_label))
            .when(self.is_multiple(), |this| {
                this.child(
                    h_flex().justify_end().child(
                        Button::new("save-selection", "Save")
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .loading(is_running)
                            .disabled(is_running || problem.is_some())
                            .when_some(problem, |this, problem| {
                                this.tooltip(Tooltip::text(problem))
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
                )
            })
    }
}

fn error_label(error: SharedString) -> Label {
    Label::new(error).size(LabelSize::Small).color(Color::Error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(kind: FieldKind, value: FieldValue, is_required: bool) -> Field {
        Field {
            id: "assignee".into(),
            name: "Field".into(),
            kind,
            value,
            can_edit: true,
            is_required,
        }
    }

    fn user(id: &'static str) -> User {
        User {
            account_id: id.into(),
            name: id.into(),
            avatar_url: None,
        }
    }

    fn choice(name: &'static str) -> Choice {
        Choice {
            id: name.into(),
            name: name.into(),
        }
    }

    #[test]
    fn test_parse_date() {
        assert_eq!(parse_date("2026-12-31").as_deref(), Some("2026-12-31"));
        assert_eq!(parse_date("2028-2-9").as_deref(), Some("2028-02-09"));
        assert_eq!(parse_date("2028-02-29").as_deref(), Some("2028-02-29"));
        for invalid in [
            "",
            "2026-02-29",
            "2026-13-01",
            "2026-00-01",
            "2026-01-32",
            "26-01-01",
            "31-12-2026",
            "2026-12",
            "2026-12-31-1",
            "2026-+1-01",
            "tomorrow",
        ] {
            assert_eq!(parse_date(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn test_parse_field_value() {
        let number = field(FieldKind::Number, FieldValue::Empty, false);
        assert_eq!(
            parse_field_value(&number, " 3 "),
            Ok(FieldValue::Number(3.))
        );
        assert_eq!(parse_field_value(&number, ""), Ok(FieldValue::Empty));
        for invalid in ["three", "NaN", "inf", "3,5"] {
            assert!(parse_field_value(&number, invalid).is_err(), "{invalid}");
        }
        let required = field(FieldKind::Text, FieldValue::Empty, true);
        assert!(parse_field_value(&required, "  ").is_err());
        assert_eq!(
            parse_field_value(&required, "a"),
            Ok(FieldValue::Text("a".into()))
        );
    }

    #[test]
    fn test_field_text_of_numbers() {
        assert_eq!(field_text(&FieldValue::Number(3.)), "3");
        assert_eq!(field_text(&FieldValue::Number(0.5)), "0.5");
    }

    #[test]
    fn test_merge_selection_keeps_changes_of_others() {
        // The user removed "b" and added "d", while someone else removed "a" and
        // added "e".
        assert_eq!(
            merge_selection(&["a", "b", "c"], &["a", "c", "d"], &["b", "c", "e"]),
            ["c", "e", "d"]
        );
        assert_eq!(
            merge_selection(&["a"], &["a", "b"], &["a", "b"]),
            ["a", "b"]
        );
        assert!(merge_selection(&["a"], &[], &["a"]).is_empty());
    }

    #[test]
    fn test_menu_items_of_people() {
        let me = user("me");
        let loaded = [MenuItem::User(me.clone()), MenuItem::User(user("other"))];
        let optional = field(FieldKind::User, FieldValue::Empty, false);
        assert_eq!(
            menu_items(&optional, "", &me, &loaded, &[]),
            [
                MenuItem::Empty,
                MenuItem::Me(me.clone()),
                MenuItem::User(user("other"))
            ]
        );
        assert_eq!(menu_items(&optional, "m", &me, &loaded, &[]), loaded);
        let required = field(FieldKind::User, FieldValue::Empty, true);
        assert_eq!(
            menu_items(&required, "", &me, &[], &[]),
            [MenuItem::Me(me.clone())]
        );
    }

    #[test]
    fn test_menu_items_of_choices_and_labels() {
        let me = user("me");
        let priority = field(
            FieldKind::Choice(vec![choice("High"), choice("Low")]),
            FieldValue::Empty,
            true,
        );
        assert_eq!(
            menu_items(&priority, "hi", &me, &[], &[]),
            [MenuItem::Choice(choice("High"))]
        );

        let labels = field(FieldKind::Labels, FieldValue::Empty, false);
        let label = |name: &'static str| MenuItem::Label(name.into());
        assert_eq!(
            menu_items(&labels, "", &me, &[label("a"), label("b")], &[label("b")]),
            [label("b"), label("a")]
        );
        assert_eq!(
            menu_items(&labels, "a", &me, &[label("ab")], &[]),
            [label("a"), label("ab")]
        );
        assert_eq!(
            menu_items(&labels, "a b", &me, &[label("ab")], &[]),
            [label("ab")]
        );
    }
}
