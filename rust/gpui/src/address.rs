use super::Browser;
use crate::theme::*;
use gpui::{Context, KeyDownEvent, div, prelude::*, px, rgb};
use std::sync::mpsc::SyncSender;

pub(crate) struct Address {
    pub text: String,
    pub reply: SyncSender<Option<String>>,
}

impl Browser {
    fn edit(&mut self, value: &str, cx: &mut Context<Self>) {
        let Some(form) = self.address.as_mut() else {
            return;
        };
        match value {
            "Cancel" | "Connect" => {
                if value == "Connect" && form.text.trim().is_empty() {
                    return;
                }
                let form = self.address.take().unwrap();
                let _ = form
                    .reply
                    .try_send((value == "Connect").then_some(form.text));
            }
            "Delete" => {
                form.text.pop();
            }
            "Clear" => form.text.clear(),
            "Paste" => {
                if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    append(&mut form.text, &text);
                }
            }
            _ => append(&mut form.text, value),
        }
        cx.notify();
    }

    pub(super) fn address_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if k.modifiers.control {
            if k.key == "v" {
                self.edit("Paste", cx)
            }
            return;
        }
        if k.modifiers.alt || k.modifiers.platform {
            return;
        }
        match k.key.as_str() {
            "escape" => self.edit("Cancel", cx),
            "enter" if !event.is_held => self.edit("Connect", cx),
            "backspace" => self.edit("Delete", cx),
            _ => {
                let text = k.key_char.as_deref().unwrap_or(&k.key);
                if text.chars().count() == 1 {
                    self.edit(text, cx)
                }
            }
        }
    }

    pub(super) fn address_form(
        &self,
        form: &Address,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let empty = form.text.is_empty();
        let keys = [
            ["1", "2", "3", "Delete"],
            ["4", "5", "6", "Clear"],
            ["7", "8", "9", "Paste"],
            [".", "0", ":", ","],
        ];
        let mut panel = div()
            .flex()
            .flex_col()
            .w(px(500.))
            .gap_3()
            .p_6()
            .aria_surface()
            .child(div().aria_heading(22.).child("Enter address"))
            .child(
                div()
                    .aria_caption()
                    .child("Type or paste a hostname, or use the keypad for an IP address."),
            )
            .child(
                div()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(ACCENT))
                    .rounded_lg()
                    .px_4()
                    .h(px(54.))
                    .flex()
                    .items_center()
                    .font_family("Consolas")
                    .text_size(px(20.))
                    .text_color(rgb(if empty { MUTED } else { TEXT }))
                    .child(if empty {
                        "192.168.1.20".to_string()
                    } else {
                        let start = form.text.chars().count().saturating_sub(32);
                        format!(
                            "{}{}▏",
                            if start > 0 { "…" } else { "" },
                            form.text.chars().skip(start).collect::<String>()
                        )
                    }),
            );
        for row in keys
            .iter()
            .map(|row| row.as_slice())
            .chain([["Cancel", "Connect"].as_slice()])
        {
            panel = panel.child(div().flex().gap_2().children(row.iter().map(|&label| {
                let primary = label == "Connect" && !form.text.trim().is_empty();
                div()
                    .id(label)
                    .aria_control()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(if primary { ACCENT } else { LINE }))
                    .text_color(rgb(if primary { BG } else { TEXT }))
                    .text_size(px(if label.len() == 1 { 20. } else { 16. }))
                    .when(label != "Connect" || primary, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(rgb(if primary { PRIMARY_HOVER } else { KEY_HOVER })))
                            .active(|s| s.bg(rgb(SELECTED)).text_color(rgb(ACCENT)))
                            .on_click(cx.listener(move |s, _, _, cx| s.edit(label, cx)))
                    })
                    .when(label == "Connect" && !primary, |d| d.text_color(rgb(MUTED)))
                    .child(label)
            })));
        }
        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .child(panel)
    }
}

fn append(target: &mut String, text: &str) {
    let space = 255usize.saturating_sub(target.chars().count());
    target.extend(text.chars().filter(|c| !c.is_control()).take(space));
}

#[test]
fn pasted_address_is_bounded_and_cannot_submit() {
    let mut field = "192.".to_owned();
    append(&mut field, "168.1.20\r\n");
    assert_eq!(field, "192.168.1.20");
    append(&mut field, &"é".repeat(300));
    assert_eq!(field.chars().count(), 255);
}
