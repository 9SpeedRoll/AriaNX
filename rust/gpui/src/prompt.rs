use super::Browser;
use crate::theme::*;
use artemis_client::preferences::{KEYS, Reply};
use artemis_ui::presentation::{BUTTON_NAMES, KeyboardRequest};
use gpui::{Context, KeyDownEvent, div, prelude::*, px, rgb};
use std::sync::mpsc::SyncSender;
use zeroize::Zeroizing;

pub(crate) enum Prompt {
    Text {
        title: String,
        hint: String,
        text: Zeroizing<String>,
        limit: usize,
        numeric: bool,
        sensitive: bool,
        reply: SyncSender<Reply<String>>,
    },
    Buttons {
        mask: u64,
        reply: SyncSender<Reply<u64>>,
    },
}
impl Prompt {
    pub fn text(r: &KeyboardRequest, reply: SyncSender<Reply<String>>) -> Self {
        Self::Text {
            title: r.title.clone(),
            hint: r.hint.clone(),
            text: Zeroizing::new(if r.sensitive {
                String::new()
            } else {
                r.initial.clone()
            }),
            limit: r.limit,
            numeric: r.numeric,
            sensitive: r.sensitive,
            reply,
        }
    }
    pub fn buttons(reply: SyncSender<Reply<u64>>) -> Self {
        Self::Buttons { mask: 0, reply }
    }
}
impl Browser {
    fn finish_prompt(&mut self, save: bool, cx: &mut Context<Self>) {
        match self.prompt.take() {
            Some(Prompt::Text {
                mut text, reply, ..
            }) => {
                let _ = reply.try_send(if save {
                    Reply::Submitted(std::mem::take(&mut *text))
                } else {
                    Reply::Cancelled
                });
            }
            Some(Prompt::Buttons { mask, reply }) => {
                let _ = reply.try_send(if save {
                    Reply::Submitted(mask)
                } else {
                    Reply::Cancelled
                });
            }
            None => {}
        }
        cx.notify();
    }
    pub(super) fn prompt_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if matches!(k.key.as_str(), "enter" | "escape") {
            if !event.is_held {
                self.finish_prompt(k.key == "enter", cx);
            }
            return;
        }
        let Some(Prompt::Text {
            text,
            limit,
            numeric,
            ..
        }) = &mut self.prompt
        else {
            return;
        };
        if k.key == "backspace" {
            text.pop();
        } else {
            let value = if k.modifiers.control && k.key == "v" {
                cx.read_from_clipboard()
                    .and_then(|c| c.text())
                    .unwrap_or_default()
            } else if k.modifiers.control || k.modifiers.platform || k.modifiers.alt {
                return;
            } else if let Some(c) = k.key_char.as_deref() {
                c.to_string()
            } else if k.key == "space" {
                " ".to_string()
            } else if k.key.chars().count() == 1 {
                k.key.to_string()
            } else {
                return;
            };
            let left = limit.saturating_sub(text.chars().count());
            text.extend(
                value
                    .chars()
                    .filter(|c| !c.is_control() && (!*numeric || c.is_ascii_digit()))
                    .take(left),
            );
        }
        cx.notify();
    }
    pub(super) fn prompt_form(
        &self,
        prompt: &Prompt,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut box_ui = div()
            .aria_surface()
            .w(px(560.))
            .p_6()
            .flex()
            .flex_col()
            .gap_4();
        match prompt {
            Prompt::Text {
                title,
                hint,
                text,
                sensitive,
                ..
            } => {
                let label = if *sensitive {
                    "•".repeat(text.chars().count().min(40))
                } else {
                    text.chars()
                        .skip(text.chars().count().saturating_sub(44))
                        .collect()
                };
                box_ui = box_ui
                    .child(div().aria_heading(22.).child(title.clone()))
                    .child(div().aria_caption().child(hint.clone()))
                    .child(
                        div()
                            .aria_control()
                            .aria_focus(true, BG)
                            .p_3()
                            .overflow_hidden()
                            .child(format!("{label}▏")),
                    )
                    .child(
                        div()
                            .aria_caption()
                            .child("Ctrl+V to paste    ·    Backspace to delete"),
                    );
            }
            Prompt::Buttons { mask, .. } => {
                box_ui = box_ui.child(div().aria_heading(22.).child("Choose shortcut buttons"));
                for start in (0..KEYS.len()).step_by(5) {
                    let mut row = div().flex().gap_2();
                    for i in start..(start + 5).min(KEYS.len()) {
                        if KEYS[i] == 0 {
                            continue;
                        }
                        row = row.child(
                            div()
                                .id(("bind", i))
                                .flex_1()
                                .aria_control()
                                .aria_focus(mask & KEYS[i] != 0, LINE)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .child(BUTTON_NAMES[i])
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(Prompt::Buttons { mask, .. }) = &mut s.prompt {
                                        *mask ^= KEYS[i];
                                        cx.notify();
                                    }
                                })),
                        );
                    }
                    box_ui = box_ui.child(row);
                }
            }
        }
        let buttons = div()
            .flex()
            .gap_3()
            .children(["Cancel", "Apply"].into_iter().map(|name| {
                div()
                    .id(name)
                    .flex_1()
                    .aria_control()
                    .aria_focus(name == "Apply", LINE)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(rgb(TEXT))
                    .child(name)
                    .on_click(cx.listener(move |s, _, _, cx| s.finish_prompt(name == "Apply", cx)))
            }));
        div()
            .flex()
            .flex_1()
            .justify_center()
            .items_center()
            .child(box_ui.child(buttons))
    }
}
