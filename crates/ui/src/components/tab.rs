use gpui::{AnyElement, IntoElement, Stateful};
use smallvec::SmallVec;

use crate::prelude::*;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabCloseSide {
    Start,
    End,
}

#[derive(IntoElement, RegisterComponent)]
pub struct Tab {
    div: Stateful<Div>,
    selected: bool,
    close_side: TabCloseSide,
    start_slot: Option<AnyElement>,
    end_slot: Option<AnyElement>,
    children: SmallVec<[AnyElement; 2]>,
}

impl Tab {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            div: div()
                .id(id.clone())
                .debug_selector(|| format!("TAB-{}", id)),
            selected: false,
            close_side: TabCloseSide::End,
            start_slot: None,
            end_slot: None,
            children: SmallVec::new(),
        }
    }

    pub fn close_side(mut self, close_side: TabCloseSide) -> Self {
        self.close_side = close_side;
        self
    }

    pub fn start_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.start_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.end_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn content_height(cx: &App) -> Pixels {
        DynamicSpacing::Base32.px(cx) - px(1.)
    }

    pub fn container_height(cx: &App) -> Pixels {
        DynamicSpacing::Base32.px(cx)
    }

    /// The height of the rounded background drawn inside the tab's container.
    pub fn pill_height(cx: &App) -> Pixels {
        Self::container_height(cx) - px(8.)
    }
}

impl InteractiveElement for Tab {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.div.interactivity()
    }
}

impl StatefulInteractiveElement for Tab {}

impl Toggleable for Tab {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl ParentElement for Tab {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Tab {
    #[allow(refining_impl_trait)]
    fn render(self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        // As large as the close button, whose size depends on the font size and the density.
        // Otherwise its background would cover the label. Both slots take this space even when
        // empty, which keeps the label centered.
        let slot_size = IconSize::Small.square(window, cx);
        let (text_color, tab_bg) = if self.selected {
            (
                cx.theme().colors().text,
                cx.theme().colors().tab_active_background,
            )
        } else {
            (
                cx.theme().colors().text_muted,
                cx.theme().colors().tab_inactive_background,
            )
        };
        let tab_hover_bg = cx.theme().colors().ghost_element_hover;

        let (start_slot, end_slot) = {
            let start_slot = h_flex()
                .flex_none()
                .size(slot_size)
                .justify_center()
                .children(self.start_slot);

            let end_slot = h_flex()
                .flex_none()
                .size(slot_size)
                .justify_center()
                .children(self.end_slot);

            match self.close_side {
                TabCloseSide::End => (start_slot, end_slot),
                TabCloseSide::Start => (end_slot, start_slot),
            }
        };

        self.div
            .flex()
            .items_center()
            .h(Tab::container_height(cx))
            .px_0p5()
            .cursor_pointer()
            .child(
                h_flex()
                    .group("")
                    .relative()
                    .gap_0p5()
                    .h(Tab::pill_height(cx))
                    .px(DynamicSpacing::Base02.px(cx))
                    .rounded_md()
                    .bg(tab_bg)
                    .when(!self.selected, |this| {
                        this.hover(|style| style.bg(tab_hover_bg))
                    })
                    .text_color(text_color)
                    .child(start_slot)
                    .children(self.children)
                    .child(end_slot),
            )
    }
}

impl Component for Tab {
    fn scope() -> ComponentScope {
        ComponentScope::Navigation
    }

    fn description() -> &'static str {
        "A tab component that can be used in a tabbed interface, \
        supporting different positions and states."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![example_group_with_title(
                "Variations",
                vec![
                    single_example(
                        "Default",
                        Tab::new("default").child("Default Tab").into_any_element(),
                    ),
                    single_example(
                        "Selected",
                        Tab::new("selected")
                            .toggle_state(true)
                            .child("Selected Tab")
                            .into_any_element(),
                    ),
                ],
            )])
            .into_any_element()
    }
}
