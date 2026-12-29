//! The tabs of the app: a row of glass pills.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::glass;

/// Something to do when an element is used.
pub type Act = Rc<dyn Fn(&mut Window, &mut App)>;

/// Something to do later in the view being drawn.
pub fn act<T: 'static>(
    cx: &Context<T>,
    act: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> Act {
    let this = cx.weak_entity();
    Rc::new(move |window, cx| {
        let _ = this.update(cx, |this, cx| act(this, window, cx));
    })
}

#[derive(IntoElement)]
pub struct Pill {
    id: SharedString,
    title: SharedString,
    lead: Option<AnyElement>,
    active: bool,
    dim: bool,
    click: Act,
    /// What closing does, in words, and the closing itself.
    close: Option<(SharedString, Act)>,
}

impl Pill {
    pub fn new(id: impl Into<SharedString>, title: impl Into<SharedString>, click: Act) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            lead: None,
            active: false,
            dim: false,
            click,
            close: None,
        }
    }

    pub fn lead(mut self, lead: Option<AnyElement>) -> Self {
        self.lead = lead;
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }

    pub fn on_close(mut self, text: impl Into<SharedString>, close: Act) -> Self {
        self.close = Some((text.into(), close));
        self
    }
}

impl RenderOnce for Pill {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let (hover, foreground, muted) =
            (theme.list_hover, theme.foreground, theme.muted_foreground);
        let (active, click, title) = (self.active, self.click, self.title.clone());
        let middle = self.close.as_ref().map(|(_, close)| close.clone());
        let row = h_flex()
            .id(self.id)
            .group("pill")
            // The title bar must not take a press on a tab for its own.
            .occlude()
            .flex_none()
            .h(px(28.))
            .max_w(px(210.))
            .pl(px(10.))
            .pr(px(if self.close.is_some() { 4. } else { 10. }))
            .gap_1p5()
            .rounded(px(14.))
            .text_sm()
            .cursor_pointer();
        let row = if active {
            glass::raised(row, cx).text_color(foreground)
        } else {
            row.border_1()
                .border_color(transparent_black())
                .text_color(muted)
                .hover(move |style| style.bg(hover).text_color(foreground))
        };
        row.when(self.dim, |row| row.opacity(0.6))
            .children(self.lead)
            .child(div().min_w_0().truncate().child(self.title))
            .when_some(self.close, |row, (text, close)| {
                row.child(
                    div()
                        .flex_none()
                        // Out of the way until the tab is of interest.
                        .when(!active, |this| {
                            this.invisible().group_hover("pill", |style| style.visible())
                        })
                        .child(
                            Button::new("close")
                                .ghost()
                                .xsmall()
                                .rounded(px(10.))
                                .icon(IconName::Close)
                                .tooltip(text)
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    close(window, cx);
                                }),
                        ),
                )
            })
            .when_some(middle, |row, close| {
                row.on_mouse_down(MouseButton::Middle, move |_, window, cx| close(window, cx))
            })
            .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
            .on_click(move |_, window, cx| click(window, cx))
    }
}

/// A row of tabs that scrolls when there is no room for all of them.
pub fn strip(id: &'static str, scroll: &ScrollHandle, pills: Vec<Pill>) -> Stateful<Div> {
    h_flex().id(id).min_w_0().gap_1().overflow_x_scroll().track_scroll(scroll).children(pills)
}
