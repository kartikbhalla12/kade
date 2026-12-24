//! Pieces that the conversation and the diff both show comments with.

use editor::{
    Editor,
    actions::{Newline, NewlineBelow},
};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, ImageSource,
    SharedString, TextStyleRefinement, Window,
};
use markdown::{HeadingLevelStyles, Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use time::OffsetDateTime;
use time_format::TimestampFormat;
use ui::{Avatar, prelude::*};
use zed_actions::agent::StartThreadWithPrompt;

pub fn avatar(login: &str) -> Avatar {
    Avatar::new(git_ui::github_account::avatar_source(login)).size(rems_from_px(20_f32))
}

/// Such as "3 hours ago".
pub fn relative_time(time: OffsetDateTime) -> SharedString {
    time_format::format_local_timestamp(time, OffsetDateTime::now_utc(), TimestampFormat::Relative)
        .into()
}

fn comment_markdown_style(window: &Window, cx: &App) -> MarkdownStyle {
    let mut style = MarkdownStyle::themed(MarkdownFont::Editor, window, cx);
    let font_size = rems(0.875);
    let line_height = relative(1.6);
    style.base_text_style.font_size = font_size.into();
    style.base_text_style.line_height = line_height;
    // The text is laid out with the size of its container.
    style.container_style.text.font_size = Some(font_size.into());
    style.container_style.text.line_height = Some(line_height);
    style.paragraph_line_height = line_height;
    let heading = |size: f32| {
        Some(TextStyleRefinement {
            font_size: Some(rems(size).into()),
            font_weight: Some(FontWeight::SEMIBOLD),
            line_height: Some(relative(1.4)),
            ..TextStyleRefinement::default()
        })
    };
    style.heading_level_styles = Some(HeadingLevelStyles {
        h1: heading(1.25),
        h2: heading(1.125),
        h3: heading(1.),
        h4: heading(0.9375),
        h5: heading(0.875),
        h6: heading(0.875),
    });
    // GitHub keeps the line breaks of comments.
    style.soft_break_as_hard_break = true;
    style
}

pub fn comment_markdown(markdown: Entity<Markdown>, window: &Window, cx: &App) -> MarkdownElement {
    MarkdownElement::new(markdown, comment_markdown_style(window, cx))
        .on_url_click(|url, _, cx| open_web_url(&url, cx))
        .image_resolver(|url, _| {
            is_github_image(url).then(|| ImageSource::from(SharedString::from(url.to_string())))
        })
}

/// Loading an image from anywhere else would tell its owner who reads the comment.
fn is_github_image(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some_and(|host| {
                host == "github.com" || host.ends_with(".githubusercontent.com")
            })
    })
}

pub fn open_web_url(url: &str, cx: &mut App) {
    if url.starts_with("https://") || url.starts_with("http://") {
        cx.open_url(url);
    }
}

/// What to show of a comment that has room for one line.
pub fn first_line(body: &str) -> &str {
    let line = body
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    if line.trim_start().starts_with("```suggestion") {
        "Suggested a change"
    } else {
        line
    }
}

/// GitHub adds pasted images as `<img>` tags, which are only drawn when they are
/// not in the middle of text. This turns the others into Markdown images.
pub fn show_images(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut is_code = false;
    let mut is_html = false;
    let mut starts_block = true;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            is_code = !is_code;
        }
        if trimmed.is_empty() {
            is_html = false;
            starts_block = true;
        } else if starts_block {
            is_html = trimmed.starts_with('<') && !trimmed.starts_with("<img");
            starts_block = false;
        }
        if is_fence || is_code || is_html {
            shown.push_str(line);
        } else {
            show_images_in_line(line, &mut shown);
        }
    }
    shown
}

fn show_images_in_line(mut line: &str, shown: &mut String) {
    let mut is_code_span = false;
    while let Some((before, tag)) = line.split_once("<img ") {
        is_code_span ^= before.matches('`').count() % 2 == 1;
        let Some((attributes, after)) = tag.split_once('>') else {
            break;
        };
        shown.push_str(before);
        let source = attribute(attributes, "src").filter(|source| {
            source.starts_with("https://") && !source.contains([' ', '(', ')', '<'])
        });
        match source {
            Some(source) if !is_code_span => {
                let description = attribute(attributes, "alt")
                    .unwrap_or("image")
                    .replace(['[', ']'], "");
                shown.push_str(&format!("![{description}]({source})"));
            }
            _ => shown.push_str(&format!("<img {attributes}>")),
        }
        line = after;
    }
    shown.push_str(line);
}

fn attribute<'a>(attributes: &'a str, name: &str) -> Option<&'a str> {
    let (_, value) = attributes.split_once(&format!("{name}=\""))?;
    Some(value.split_once('"')?.0)
}

/// Opens a new Claude chat with this text in its message box, without sending it.
pub fn open_in_claude(prompt: String, window: &mut Window, cx: &mut App) {
    window.dispatch_action(
        Box::new(StartThreadWithPrompt {
            prompt: prompt.into(),
        }),
        cx,
    );
}

pub enum CommentEditorEvent {
    /// Cmd-Enter was pressed.
    Submit,
    /// Escape was pressed.
    Cancel,
}

/// A box for writing Markdown that grows with its text.
pub struct CommentEditor {
    editor: Entity<Editor>,
}

impl EventEmitter<CommentEditorEvent> for CommentEditor {}

impl CommentEditor {
    pub fn new(placeholder: &str, text: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(3, 20, window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            editor.set_soft_wrap();
            editor.set_show_gutter(false, cx);
            editor.set_show_wrap_guides(false, cx);
            editor.set_show_indent_guides(false, cx);
            if !text.is_empty() {
                editor.set_text(text, window, cx);
            }
            editor
        });
        Self { editor }
    }

    /// Without surrounding whitespace.
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx).trim().to_string()
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.clear(window, cx));
    }

    /// While a request is running.
    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_read_only(read_only);
            cx.notify();
        });
    }

    fn insert_newline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            if !editor.read_only(cx) {
                editor.newline(&Newline, window, cx);
            }
        });
    }
}

impl Focusable for CommentEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for CommentEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .px_2()
            .py_1p5()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().editor_background)
            // Outside of a full editor, Enter and Cmd-Enter are bound to the menu
            // actions. Inside one, such as in the diff, they add lines.
            .capture_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                cx.stop_propagation();
                this.insert_newline(window, cx);
            }))
            .capture_action(cx.listener(|_, _: &menu::SecondaryConfirm, _, cx| {
                cx.stop_propagation();
                cx.emit(CommentEditorEvent::Submit);
            }))
            .capture_action(cx.listener(|_, _: &NewlineBelow, _, cx| {
                cx.stop_propagation();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_only_images_on_github_are_loaded() {
        assert!(is_github_image(
            "https://github.com/user-attachments/assets/1"
        ));
        assert!(is_github_image(
            "https://user-images.githubusercontent.com/1.png"
        ));
        assert!(!is_github_image("http://github.com/1.png"));
        assert!(!is_github_image("https://github.com.evil.test/1.png"));
        assert!(!is_github_image("https://evilgithubusercontent.com/1.png"));
        assert!(!is_github_image("file:///tmp/1.png"));
    }

    #[test]
    fn test_show_images() {
        assert_eq!(
            show_images(
                "Before: <img width=\"3\" alt=\"a [b]\" src=\"https://x.test/1\" /> after\n"
            ),
            "Before: ![a b](https://x.test/1) after\n"
        );
        for unchanged in [
            "`<img src=\"https://x.test/1\">`",
            "```\n<img src=\"https://x.test/1\">\n```",
            "<p>\n<img src=\"https://x.test/1\">\n</p>",
            "<img src=\"file:///etc/passwd\">",
            "a < b, <img src",
        ] {
            assert_eq!(show_images(unchanged), unchanged);
        }
    }
}
