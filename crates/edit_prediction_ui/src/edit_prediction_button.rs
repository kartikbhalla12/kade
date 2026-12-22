use anyhow::Result;
use claude_completion::{ClaudeAccount, ClaudeCompletionStore};
use edit_prediction_types::EditPredictionDelegateHandle;
use editor::{
    Editor, MultiBufferOffset, SelectionEffects, actions::ShowEditPrediction, scroll::Autoscroll,
};
use fs::Fs;
use gpui::{
    Action, Anchor, App, AsyncWindowContext, Entity, FocusHandle, Focusable, IntoElement,
    ParentElement, Render, Subscription, TaskExt, WeakEntity, actions, div,
};
use indoc::indoc;
use language::{
    EditPredictionsMode, File, Language,
    language_settings::{
        AllLanguageSettings, ClaudeCompletionTrigger, EditPredictionProvider, LanguageSettings,
        all_language_settings,
    },
};
use project::{DisableAiSettings, Project};
use settings::{
    Settings, SettingsContent, SettingsStore, SplicingVec, find_value_range_in_json_text,
    update_settings_file,
};
use std::{ops::Range, sync::Arc};
use ui::{
    ContextMenu, ContextMenuEntry, DocumentationSide, IconButton, IconButtonShape, Indicator,
    PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*,
};
use util::ResultExt as _;

use workspace::{
    HideStatusItem, StatusItemView, Workspace, create_and_open_local_file, item::ItemHandle,
};

actions!(
    edit_prediction,
    [
        /// Toggles the edit prediction menu.
        ToggleMenu
    ]
);

pub struct EditPredictionButton {
    editor_subscription: Option<(Subscription, usize)>,
    editor_enabled: Option<bool>,
    editor_show_predictions: bool,
    editor_focus_handle: Option<FocusHandle>,
    language: Option<Arc<Language>>,
    file: Option<Arc<dyn File>>,
    edit_prediction_provider: Option<Arc<dyn EditPredictionDelegateHandle>>,
    fs: Arc<dyn Fs>,
    popover_menu_handle: PopoverMenuHandle<ContextMenu>,
    project: WeakEntity<Project>,
}

impl Render for EditPredictionButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Return empty div if AI is disabled
        if DisableAiSettings::get_global(cx).disable_ai {
            return div().hidden();
        }

        let language_settings = all_language_settings(None, cx);

        if !language_settings.edit_predictions.button {
            return div().hidden();
        }

        match language_settings.edit_predictions.provider {
            EditPredictionProvider::Claude => {
                let enabled = self.editor_enabled.unwrap_or(true);
                let (problem, tooltip_meta) = match self.claude_account(cx) {
                    Some((store, account)) => {
                        let summary = store.read(cx).usage_summary(&account);
                        let is_paused = summary.paused.is_some();
                        let status = summary.paused.unwrap_or_else(|| account.name.clone());
                        (is_paused, status)
                    }
                    None => (true, "Choose a Claude account for this project".into()),
                };
                let this = cx.weak_entity();
                let indicator = if problem {
                    Some(Color::Error)
                } else if !enabled {
                    Some(Color::Ignored)
                } else {
                    None
                };

                div().child(
                    PopoverMenu::new("claude")
                        .menu(move |window, cx| {
                            this.update(cx, |this, cx| this.build_claude_context_menu(window, cx))
                                .ok()
                        })
                        .anchor(Anchor::BottomRight)
                        .trigger_with_tooltip(
                            IconButton::new("claude-icon", IconName::AiClaude)
                                .shape(IconButtonShape::Square)
                                .tab_index(0isize)
                                .aria_label("Edit Prediction")
                                .when_some(indicator, |this, color| {
                                    this.indicator(Indicator::dot().color(color))
                                        .indicator_border_color(Some(
                                            cx.theme().colors().status_bar_background,
                                        ))
                                }),
                            move |_window, cx| {
                                Tooltip::with_meta(
                                    "Edit Prediction",
                                    Some(&ToggleMenu),
                                    tooltip_meta.clone(),
                                    cx,
                                )
                            },
                        )
                        .with_handle(self.popover_menu_handle.clone()),
                )
            }
            _ => div().hidden(),
        }
    }
}

impl EditPredictionButton {
    pub fn new(
        fs: Arc<dyn Fs>,
        popover_menu_handle: PopoverMenuHandle<ContextMenu>,
        project: Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_global::<SettingsStore>(move |_, cx| cx.notify())
            .detach();

        if let Some(store) = ClaudeCompletionStore::try_global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
        }

        Self {
            editor_subscription: None,
            editor_enabled: None,
            editor_show_predictions: true,
            editor_focus_handle: None,
            language: None,
            file: None,
            edit_prediction_provider: None,
            popover_menu_handle,
            project: project.downgrade(),
            fs,
        }
    }

    pub fn build_language_settings_menu(&self, mut menu: ContextMenu, cx: &mut App) -> ContextMenu {
        let fs = self.fs.clone();

        menu = menu.header("Show Edit Predictions For");

        let language_state = self.language.as_ref().map(|language| {
            (
                language.clone(),
                LanguageSettings::resolve(None, Some(&language.name()), cx).show_edit_predictions,
            )
        });

        if let Some(editor_focus_handle) = self.editor_focus_handle.clone() {
            let entry = ContextMenuEntry::new("This Buffer")
                .toggleable(IconPosition::Start, self.editor_show_predictions)
                .action(Box::new(editor::actions::ToggleEditPrediction))
                .handler(move |window, cx| {
                    editor_focus_handle.dispatch_action(
                        &editor::actions::ToggleEditPrediction,
                        window,
                        cx,
                    );
                });

            match language_state.clone() {
                Some((language, false)) => {
                    menu = menu.item(entry.disabled(true).documentation_aside(
                        DocumentationSide::Left,
                        move |_cx| {
                            Label::new(format!(
                                "Edit predictions are disabled for {}",
                                language.name()
                            ))
                            .into_any_element()
                        },
                    ));
                }
                Some(_) | None => menu = menu.item(entry),
            }
        }

        if let Some((language, language_enabled)) = language_state {
            let fs = fs.clone();
            let language_name = language.name();

            menu = menu.toggleable_entry(
                language_name.clone(),
                language_enabled,
                IconPosition::Start,
                None,
                move |_, cx| {
                    telemetry::event!(
                        "Edit Prediction Setting Changed",
                        setting = "language",
                        language = language_name.to_string(),
                        enabled = !language_enabled,
                    );
                    toggle_show_edit_predictions_for_language(language.clone(), fs.clone(), cx)
                },
            );
        }

        let settings = AllLanguageSettings::get_global(cx);

        let globally_enabled = settings.show_edit_predictions(None, cx);
        let entry = ContextMenuEntry::new("All Files")
            .toggleable(IconPosition::Start, globally_enabled)
            .action(workspace::ToggleEditPrediction.boxed_clone())
            .handler(|window, cx| {
                window.dispatch_action(workspace::ToggleEditPrediction.boxed_clone(), cx)
            });
        menu = menu.item(entry);

        let current_mode = settings.edit_predictions_mode();
        let subtle_mode = matches!(current_mode, EditPredictionsMode::Subtle);
        let eager_mode = matches!(current_mode, EditPredictionsMode::Eager);

        menu = menu
                .separator()
                .header("Display Modes")
                .item(
                    ContextMenuEntry::new("Eager")
                        .toggleable(IconPosition::Start, eager_mode)
                        .documentation_aside(DocumentationSide::Left, move |_| {
                            Label::new("Display predictions inline when there are no language server completions available.").into_any_element()
                        })
                        .handler({
                            let fs = fs.clone();
                            move |_, cx| {
                                telemetry::event!(
                                    "Edit Prediction Setting Changed",
                                    setting = "mode",
                                    value = "eager",
                                );
                                toggle_edit_prediction_mode(fs.clone(), EditPredictionsMode::Eager, cx)
                            }
                        }),
                )
                .item(
                    ContextMenuEntry::new("Subtle")
                        .toggleable(IconPosition::Start, subtle_mode)
                        .documentation_aside(DocumentationSide::Left, move |_| {
                            Label::new(concat!(
                                "Display predictions inline only when holding a modifier key (",
                                ui::alt_key_name!(),
                                " by default)."
                            ))
                            .into_any_element()
                        })
                        .handler({
                            let fs = fs.clone();
                            move |_, cx| {
                                telemetry::event!(
                                    "Edit Prediction Setting Changed",
                                    setting = "mode",
                                    value = "subtle",
                                );
                                toggle_edit_prediction_mode(fs.clone(), EditPredictionsMode::Subtle, cx)
                            }
                        }),
                );

        menu = menu.separator().header("Privacy");

        menu = menu.item(
            ContextMenuEntry::new("Configure Excluded Files")
                .icon(IconName::Lock)
                .icon_color(Color::Muted)
                .documentation_aside(DocumentationSide::Left, |_| {
                    Label::new(indoc!{"
                        Open your settings to add sensitive paths for which Zed will never predict edits."}).into_any_element()
                })
                .handler(move |window, cx| {
                    telemetry::event!(
                        "Edit Prediction Menu Action",
                        action = "configure_excluded_files",
                    );
                    if let Some(workspace) = Workspace::for_window(window, cx) {
                        let workspace = workspace.downgrade();
                        window
                            .spawn(cx, async |cx| {
                                open_disabled_globs_setting_in_editor(
                                    workspace,
                                    cx,
                                ).await
                            })
                            .detach_and_log_err(cx);
                    }
                }),
        );

        if !self.editor_enabled.unwrap_or(true) {
            let icons = self
                .edit_prediction_provider
                .as_ref()
                .map(|p| p.icons(cx))
                .unwrap_or_else(|| {
                    edit_prediction_types::EditPredictionIconSet::new(IconName::ZedPredict)
                });
            menu = menu.item(
                ContextMenuEntry::new("This file is excluded.")
                    .disabled(true)
                    .icon(icons.disabled)
                    .icon_size(IconSize::Small),
            );
        }

        if let Some(editor_focus_handle) = self.editor_focus_handle.clone() {
            menu = menu
                .separator()
                .header("Actions")
                .item(
                    ContextMenuEntry::new("Predict Edit at Cursor")
                        .action(Box::new(ShowEditPrediction))
                        .handler({
                            let editor_focus_handle = editor_focus_handle.clone();
                            move |window, cx| {
                                telemetry::event!(
                                    "Edit Prediction Menu Action",
                                    action = "predict_at_cursor",
                                );
                                editor_focus_handle.dispatch_action(
                                    &ShowEditPrediction,
                                    window,
                                    cx,
                                );
                            }
                        }),
                )
                .context(editor_focus_handle);
        }

        menu
    }

    fn claude_account(&self, cx: &App) -> Option<(Entity<ClaudeCompletionStore>, ClaudeAccount)> {
        let store = ClaudeCompletionStore::try_global(cx)?;
        let account = store
            .read(cx)
            .account_for_project(&self.project.upgrade()?, cx)?;
        Some((store, account))
    }

    fn build_claude_context_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        ContextMenu::build(window, cx, |mut menu, _, cx| {
            let current = self.claude_account(cx);

            menu = menu.header("Claude Account for This Project");
            let accounts = ClaudeAccount::all(cx);
            if accounts.is_empty() {
                menu = menu.label("Add an agent server that sets CLAUDE_CONFIG_DIR");
            }
            for account in accounts {
                let is_current = current
                    .as_ref()
                    .is_some_and(|(_, current)| *current == account);
                let project = self.project.clone();
                let name = account.name;
                menu = menu.toggleable_entry(
                    name.clone(),
                    is_current,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        if let Some(project) = project.upgrade() {
                            claude_completion::choose_account(&project, name.clone(), cx);
                        }
                    },
                );
            }

            if let Some((store, account)) = current {
                let summary = store.read(cx).usage_summary(&account);
                menu = menu.separator().header("Usage").label(format!(
                    "{} completions requested today",
                    summary.requests_today
                ));
                if let Some(percent) = summary.five_hour_percent {
                    menu = menu.label(format!("{percent}% of the 5-hour limit used"));
                }
                if let Some(percent) = summary.weekly_percent {
                    menu = menu.label(format!("{percent}% of the weekly limit used"));
                }
                if let Some(paused) = summary.paused {
                    menu = menu.label(paused);
                }
            }

            menu = menu.separator().header("Request Completions");
            let current_trigger = all_language_settings(None, cx)
                .edit_predictions
                .claude
                .trigger;
            for (label, trigger) in [
                ("When Typing Pauses", ClaudeCompletionTrigger::Automatic),
                ("Only on Shortcut", ClaudeCompletionTrigger::Manual),
            ] {
                let fs = self.fs.clone();
                let action = (trigger == ClaudeCompletionTrigger::Manual)
                    .then(|| ShowEditPrediction.boxed_clone());
                menu = menu.toggleable_entry(
                    label,
                    trigger == current_trigger,
                    IconPosition::Start,
                    action,
                    move |_, cx| {
                        update_settings_file(fs.clone(), cx, move |settings, _| {
                            settings
                                .project
                                .all_languages
                                .edit_predictions
                                .get_or_insert_default()
                                .claude
                                .get_or_insert_default()
                                .trigger = Some(trigger);
                        });
                    },
                );
            }

            self.build_language_settings_menu(menu.separator(), cx)
        })
    }

    pub fn update_enabled(&mut self, editor: Entity<Editor>, cx: &mut Context<Self>) {
        let editor = editor.read(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let suggestion_anchor = editor.selections.newest_anchor().start;
        let language = snapshot.language_at(suggestion_anchor);
        let file = snapshot.file_at(suggestion_anchor).cloned();
        self.editor_enabled = {
            let file = file.as_ref();
            Some(
                file.map(|file| {
                    all_language_settings(Some(file), cx)
                        .edit_predictions_enabled_for_file(file, cx)
                })
                .unwrap_or(true),
            )
        };
        self.editor_show_predictions = editor.edit_predictions_enabled();
        self.edit_prediction_provider = editor.edit_prediction_provider();
        self.language = language.cloned();
        self.file = file;
        self.editor_focus_handle = Some(editor.focus_handle(cx));

        cx.notify();
    }
}

impl StatusItemView for EditPredictionButton {
    fn set_active_pane_item(
        &mut self,
        item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = item.and_then(|item| item.act_as::<Editor>(cx)) {
            self.editor_subscription = Some((
                cx.observe(&editor, Self::update_enabled),
                editor.entity_id().as_u64() as usize,
            ));
            self.update_enabled(editor, cx);
        } else {
            self.language = None;
            self.editor_subscription = None;
            self.editor_enabled = None;
        }
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings
                .project
                .all_languages
                .edit_predictions
                .get_or_insert_default()
                .button = Some(false);
        }))
    }
}

fn initialize_disabled_globs_setting(file: &mut SettingsContent) {
    file.project
        .all_languages
        .edit_predictions
        .get_or_insert_with(Default::default)
        .disabled_globs
        .get_or_insert_with(|| SplicingVec::from(vec![SplicingVec::REST.to_string()]));
}

fn disabled_globs_content_range(text: &str) -> Option<Range<usize>> {
    let array_range = find_value_range_in_json_text(text, &["edit_predictions", "disabled_globs"])?;
    let content = text
        .get(array_range.clone())?
        .strip_prefix('[')?
        .strip_suffix(']')?;
    let start = array_range.start + 1 + (content.len() - content.trim_start().len());
    Some(start..start + content.trim().len())
}

async fn open_disabled_globs_setting_in_editor(
    workspace: WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let settings_editor = workspace
        .update_in(cx, |_, window, cx| {
            create_and_open_local_file(paths::settings_file(), window, cx, || {
                settings::initial_user_settings_content().as_ref().into()
            })
        })?
        .await?
        .downcast::<Editor>()
        .unwrap();

    settings_editor
        .downgrade()
        .update_in(cx, |item, window, cx| {
            let text = item.buffer().read(cx).snapshot(cx).text();

            let settings = cx.global::<SettingsStore>();

            let Some(edits) = settings
                .edits_for_update(&text, initialize_disabled_globs_setting)
                .log_err()
            else {
                return;
            };

            if !edits.is_empty() {
                item.edit(
                    edits
                        .into_iter()
                        .map(|(r, s)| (MultiBufferOffset(r.start)..MultiBufferOffset(r.end), s)),
                    cx,
                );
            }

            let text = item.buffer().read(cx).snapshot(cx).text();

            if let Some(range) = disabled_globs_content_range(&text) {
                let range = MultiBufferOffset(range.start)..MultiBufferOffset(range.end);
                item.change_selections(
                    SelectionEffects::scroll(Autoscroll::newest()),
                    window,
                    cx,
                    |selections| {
                        selections.select_ranges(vec![range]);
                    },
                );
            }
        })?;

    anyhow::Ok(())
}

fn toggle_show_edit_predictions_for_language(
    language: Arc<Language>,
    fs: Arc<dyn Fs>,
    cx: &mut App,
) {
    let show_edit_predictions =
        all_language_settings(None, cx).show_edit_predictions(Some(&language), cx);
    update_settings_file(fs, cx, move |settings, _| {
        settings
            .project
            .all_languages
            .languages
            .0
            .entry(language.name().0.to_string())
            .or_default()
            .show_edit_predictions = Some(!show_edit_predictions);
    });
}

fn toggle_edit_prediction_mode(fs: Arc<dyn Fs>, mode: EditPredictionsMode, cx: &mut App) {
    let settings = AllLanguageSettings::get_global(cx);
    let current_mode = settings.edit_predictions_mode();

    if current_mode != mode {
        update_settings_file(fs, cx, move |settings, _cx| {
            if let Some(edit_predictions) = settings.project.all_languages.edit_predictions.as_mut()
            {
                edit_predictions.mode = Some(mode);
            } else {
                settings.project.all_languages.edit_predictions =
                    Some(settings::EditPredictionSettingsContent {
                        mode: Some(mode),
                        ..Default::default()
                    });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use settings::RootUserSettings;

    #[test]
    fn test_disabled_globs_selection_and_replacement() -> Result<()> {
        for contents in [
            r#""[.][.][.]""#,
            r#""**/[ab]/**", "...""#,
            r#""escaped\"]", "backslash\\", "...""#,
            r#""escaped\\]", "line\nbreak]", "unicode\u005d""#,
            "\n    \"é[ab]\",\n    \"...\"\n  ",
            "// Ignore filenames containing a \" character\n    \"**/private/**\"\n",
            "/* Ignore \" and ] */\n    \"**/private/**\"\n",
            "\"**/private/**\", // Keep \" and ]\n    \"...\"\n",
            r#""**/build/**", "...""#,
            "",
            "\n  ",
        ] {
            let mut text = format!(
                r#"// "disabled_globs": ["commented/**"]
{{"languages":{{"Rust":{{"disabled_globs":["nested/**"]}}}},
/* "disabled_globs": ["commented/**"] */
"edit_predictions":{{"disabled_globs":[{contents}],"mode":"subtle"}}}}"#
            );
            let mut expected = SettingsContent::parse_json_with_comments(&text)?;
            let range = disabled_globs_content_range(&text).context("disabled globs selection")?;
            assert_eq!(text.get(range.clone()), Some(contents.trim()));

            text.replace_range(range, r#""**/replacement/**", "...""#);
            expected
                .project
                .all_languages
                .edit_predictions
                .as_mut()
                .context("edit prediction settings")?
                .disabled_globs = Some(SplicingVec::from(vec![
                "**/replacement/**".to_string(),
                SplicingVec::REST.to_string(),
            ]));
            assert_eq!(SettingsContent::parse_json_with_comments(&text)?, expected);
        }
        Ok(())
    }

    #[gpui::test]
    fn test_initialize_disabled_globs_setting(cx: &mut App) {
        let store = SettingsStore::new(cx, &settings::default_settings());

        let cases: &[(&str, &[&str])] = &[
            ("", &[SplicingVec::REST]),
            (r#"{}"#, &[SplicingVec::REST]),
            (r#"{"edit_predictions":{}}"#, &[SplicingVec::REST]),
            (
                r#"{"edit_predictions":{"mode":"subtle"}}"#,
                &[SplicingVec::REST],
            ),
            (r#"{"edit_predictions":{"disabled_globs":[]}}"#, &[]),
            (
                r#"{"edit_predictions":{"disabled_globs":["**/build/**"]}}"#,
                &["**/build/**"],
            ),
            (
                r#"{"edit_predictions":{"disabled_globs":["...","**/build/**"]}}"#,
                &[SplicingVec::REST, "**/build/**"],
            ),
            (
                r#"{"edit_predictions":{"disabled_globs":["[.][.][.]"]}}"#,
                &["[.][.][.]"],
            ),
        ];
        for &(content, expected_globs) in cases {
            let original = if content.is_empty() { "{}" } else { content };
            let mut expected_content = SettingsContent::parse_json_with_comments(original)
                .expect("settings content parses");
            let original_globs = &mut expected_content
                .project
                .all_languages
                .edit_predictions
                .get_or_insert_with(Default::default)
                .disabled_globs;
            let already_configured = original_globs.is_some();
            *original_globs = Some(SplicingVec::from(
                expected_globs
                    .iter()
                    .map(|glob| glob.to_string())
                    .collect::<Vec<_>>(),
            ));

            let edits = store
                .edits_for_update(content, initialize_disabled_globs_setting)
                .expect("settings edits are generated");
            assert_eq!(edits.is_empty(), already_configured, "{content}");
            let mut updated = content.to_string();
            for (range, replacement) in edits {
                updated.replace_range(range, &replacement);
            }
            assert_eq!(
                SettingsContent::parse_json_with_comments(&updated)
                    .expect("updated settings parse"),
                expected_content,
                "{content}",
            );
            assert!(
                store
                    .edits_for_update(&updated, initialize_disabled_globs_setting)
                    .expect("repeated settings edits are generated")
                    .is_empty(),
                "{content}",
            );
        }
    }
}
