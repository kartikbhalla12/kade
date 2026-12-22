use claude_completion::{ClaudeCompletionStore, ClaudeEditPredictionDelegate};
use collections::HashMap;
use editor::{EditPredictionRequestTrigger, Editor};
use gpui::{AnyWindowHandle, App, AppContext as _, Context, WeakEntity};
use language::language_settings::{EditPredictionProvider, all_language_settings};
use settings::SettingsStore;
use std::{cell::RefCell, rc::Rc};
use ui::Window;
use util::ResultExt as _;

pub fn init(cx: &mut App) {
    let editors: Rc<RefCell<HashMap<WeakEntity<Editor>, AnyWindowHandle>>> = Rc::default();
    cx.observe_new({
        let editors = editors.clone();
        move |editor: &mut Editor, window, cx: &mut Context<Editor>| {
            if !editor.mode().is_full() {
                return;
            }

            let Some(window) = window else {
                return;
            };

            let editor_handle = cx.entity().downgrade();
            cx.on_release({
                let editor_handle = editor_handle.clone();
                let editors = editors.clone();
                move |_, _| {
                    editors.borrow_mut().remove(&editor_handle);
                }
            })
            .detach();

            editors
                .borrow_mut()
                .insert(editor_handle, window.window_handle());
            assign_edit_prediction_provider(
                editor,
                is_claude_enabled(cx),
                EditPredictionRequestTrigger::EditorCreated,
                window,
                cx,
            );
        }
    })
    .detach();

    cx.observe_global::<SettingsStore>({
        let mut was_enabled = is_claude_enabled(cx);
        move |cx| {
            let is_enabled = is_claude_enabled(cx);
            if is_enabled == was_enabled {
                return;
            }
            was_enabled = is_enabled;
            for (editor, window) in editors.borrow().iter() {
                window
                    .update(cx, |_, window, cx| {
                        editor.update(cx, |editor, cx| {
                            assign_edit_prediction_provider(
                                editor,
                                is_enabled,
                                EditPredictionRequestTrigger::ProviderChanged,
                                window,
                                cx,
                            );
                        })
                    })
                    .and_then(|result| result)
                    .log_err();
            }
        }
    })
    .detach();
}

fn is_claude_enabled(cx: &App) -> bool {
    all_language_settings(None, cx).edit_predictions.provider == EditPredictionProvider::Claude
}

fn assign_edit_prediction_provider(
    editor: &mut Editor,
    is_claude_enabled: bool,
    trigger: EditPredictionRequestTrigger,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let provider = is_claude_enabled
        .then(|| ClaudeCompletionStore::try_global(cx).zip(editor.project().cloned()))
        .flatten()
        .map(|(store, project)| cx.new(|_| ClaudeEditPredictionDelegate::new(store, &project)));
    editor.set_edit_prediction_provider(provider, trigger, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor::MultiBuffer;
    use gpui::{BorrowAppContext, TestAppContext};
    use project::Project;
    use workspace::AppState;

    #[gpui::test]
    async fn test_provider_follows_settings(cx: &mut TestAppContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            claude_completion::init(cx);
            app_state
        });
        let set_provider = |provider, cx: &mut TestAppContext| {
            cx.update(|cx| {
                cx.update_global::<SettingsStore, _>(|store, cx| {
                    store.update_user_settings(cx, |settings| {
                        settings
                            .project
                            .all_languages
                            .edit_predictions
                            .get_or_insert_default()
                            .provider = Some(provider);
                    });
                });
            });
        };
        set_provider(EditPredictionProvider::None, cx);
        cx.update(init);

        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let editor = cx.add_window(|window, cx| {
            let buffer = cx.new(|_| MultiBuffer::new(language::Capability::ReadWrite));
            Editor::new(
                editor::EditorMode::full(),
                buffer,
                Some(project),
                window,
                cx,
            )
        });

        for (provider, expected) in [
            (EditPredictionProvider::None, false),
            (EditPredictionProvider::Claude, true),
            (EditPredictionProvider::Copilot, false),
        ] {
            set_provider(provider, cx);
            let has_provider = editor
                .read_with(cx, |editor, _| editor.edit_prediction_provider().is_some())
                .expect("editor window is open");
            assert_eq!(has_provider, expected, "{provider:?}");
        }
    }
}
