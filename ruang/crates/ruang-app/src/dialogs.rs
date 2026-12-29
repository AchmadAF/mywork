//! Small questions the app asks.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    component::{
        WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogFooter,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::hosts::{ConfirmDone, PromptDone};

/// Asks for one line of text.
pub fn prompt(
    title: String,
    hint: Option<String>,
    value: String,
    done: PromptDone,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
    // Enter reaches both the text field and the dialog.
    let used = Rc::new(Cell::new(false));
    let finish: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new({
        let input = input.clone();
        move |window, cx| {
            if !used.replace(true) {
                let text = input.read(cx).value().to_string();
                window.close_dialog(cx);
                done(text, window, cx);
            }
        }
    });
    let submit = window.subscribe(&input, cx, {
        let finish = finish.clone();
        move |_, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                finish(window, cx);
            }
        }
    });
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        let _alive = &submit;
        if first.replace(false) {
            input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
        let (on_ok, on_click) = (finish.clone(), finish.clone());
        dialog
            .title(title.clone())
            .child(
                v_flex()
                    .gap_2()
                    .child(Input::new(&input))
                    .when_some(hint.clone(), |this, hint| this.child(div().text_sm().child(hint))),
            )
            .on_ok(move |_, window, cx| {
                on_ok(window, cx);
                false
            })
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("cancel")
                            .label("Batal")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("ok")
                            .primary()
                            .label("OK")
                            .on_click(move |_, window, cx| on_click(window, cx)),
                    ),
            )
    });
}

/// Asks before something that can't be undone.
pub fn confirm(
    title: String,
    text: String,
    button: String,
    done: ConfirmDone,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let done = done.clone();
        dialog
            .title(title.clone())
            .description(text.clone())
            .confirm()
            .ok_text(button.clone())
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Batal")
            .on_ok(move |_, window, cx| {
                done(window, cx);
                true
            })
    });
}
