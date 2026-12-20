use crate::sdl::{Event, Window};
use artemis_client::{
    control::Result,
    preferences::{Applets, Reply},
};
use artemis_display::{Frame, Mode, Page, Renderer};
use artemis_host_ui::keys::*;
use artemis_ui::presentation::KeyboardRequest;
use std::{
    cell::RefCell,
    thread::sleep,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub struct Ui<'p> {
    pub platform: &'p dyn crate::Platform,
    pub window: Window,
    canvas: RefCell<(Renderer, Frame)>,
    touch: Option<(u64, f32, f32)>,
}

pub fn menu_key(event: &Event) -> u64 {
    match *event {
        Event::Gamepad(index) => match index {
            0 => A,
            1 => B,
            2 => X,
            3 => Y,
            4 => MINUS,
            6 => PLUS,
            7 => 16,
            8 => 32,
            9 => L,
            10 => R,
            11 => UP,
            12 => DOWN,
            13 => LEFT,
            14 => RIGHT,
            _ => 0,
        },
        Event::Key {
            code,
            mods,
            down: true,
            repeat,
        } => match code {
            79 => RIGHT,
            80 => LEFT,
            81 => DOWN,
            82 => UP,
            _ if repeat => 0,
            40 if mods & 2 != 0 => PLUS,
            4 | 40 | 44 | 88 => A,
            5 | 41 => B,
            27 | 76 => X,
            28 | 59 => Y,
            43 if mods & 1 != 0 => L,
            15 => L,
            21 | 43 => R,
            75 => ZL,
            78 => ZR,
            45 | 86 => MINUS,
            46 | 87 => PLUS,
            _ => 0,
        },
        _ => 0,
    }
}

impl<'p> Ui<'p> {
    pub fn new(window: Window, platform: &'p dyn crate::Platform) -> Self {
        Self {
            platform,
            window,
            canvas: RefCell::new((Renderer::default(), Frame::new(Mode::Handheld))),
            touch: None,
        }
    }
    pub fn menu_event(&mut self) -> Option<Event> {
        let event = self.window.poll()?;
        if let Event::Finger(id, down, x, y) = event {
            let Some([x, y]) = crate::devices::menu_position(self.window.size().ok()?, x, y) else {
                self.touch = None;
                return None;
            };
            if down {
                self.touch.get_or_insert((id, x, y));
            } else if let Some((first, a, b)) = self.touch.take() {
                if first == id && (x - a).abs() < 16. && (y - b).abs() < 16. {
                    return Some(Event::Click(x, y));
                }
            }
            return None;
        }
        if matches!(event, Event::Focus(false) | Event::Redraw) {
            self.touch = None;
        }
        Some(event)
    }
    pub fn draw(&self, page: &Page) -> Result<()> {
        let (renderer, frame) = &mut *self.canvas.borrow_mut();
        renderer.draw(frame, page);
        self.window.menu(frame)
    }
    pub fn overlay(&self, page: Option<&Page>, hud: &mut crate::hud::Hud) -> Result<()> {
        let Some(page) = page else {
            return self.window.overlay(hud.draw(None));
        };
        let (renderer, frame) = &mut *self.canvas.borrow_mut();
        frame.rgba_mut().fill(0);
        renderer.draw(frame, page);
        self.window.overlay(hud.draw(Some(frame)))
    }
    pub fn status(&self, title: &str) -> Result<()> {
        self.draw(&Page::rows(
            title,
            [
                "Ctrl + Alt + Shift + Q    Disconnect",
                "LB + RB + Back + Start    Disconnect",
            ],
        ))
    }

    fn edit(&self, r: &KeyboardRequest) -> Result<Reply<String>> {
        let mut buffer = Zeroizing::new(String::with_capacity(4 * r.limit));
        if !r.sensitive {
            buffer.push_str(&r.initial);
        }
        let mut dirty = true;
        loop {
            if dirty {
                let label = if r.sensitive {
                    "Hidden input".into()
                } else {
                    let start = buffer.chars().count().saturating_sub(48);
                    format!("{}_", buffer.chars().skip(start).collect::<String>())
                };
                let mut p = Page::rows(&r.title, [label, r.hint.clone()]);
                p.footer = "Enter  Confirm    Esc  Cancel    Backspace  Delete".into();
                self.draw(&p)?;
                dirty = false;
            }
            let Some(event) = self.window.poll() else {
                sleep(Duration::from_millis(8));
                continue;
            };
            match event {
                Event::Quit => return Ok(Reply::Exit),
                Event::Key {
                    code: 41,
                    down: true,
                    ..
                }
                | Event::Gamepad(1) => return Ok(Reply::Cancelled),
                Event::Key {
                    code: 40 | 88,
                    down: true,
                    repeat: false,
                    ..
                }
                | Event::Gamepad(0) => return Ok(Reply::Submitted(std::mem::take(&mut *buffer))),
                Event::Key {
                    code: 42,
                    down: true,
                    ..
                } => {
                    buffer.pop();
                    dirty = true;
                }
                Event::Text(text) => {
                    let remaining = r.limit.saturating_sub(buffer.chars().count());
                    buffer.extend(
                        text.chars()
                            .filter(|c| !c.is_control() && (!r.numeric || c.is_ascii_digit()))
                            .take(remaining),
                    );
                    dirty = !r.sensitive;
                }
                Event::Redraw => dirty = true,
                _ => {}
            }
        }
    }
}

impl Applets for Ui<'_> {
    fn keyboard(&mut self, r: &KeyboardRequest) -> Result<Reply<String>> {
        self.window.text(true)?;
        let result = self.edit(r);
        self.window.text(false)?;
        result
    }
    fn capture(&mut self) -> Result<Reply<u64>> {
        let mut p = Page::rows(
            "Record shortcut",
            ["Press the buttons together within four seconds."],
        );
        p.footer = "Esc  Cancel".into();
        self.draw(&p)?;
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut mask = 0;
        while Instant::now() < deadline {
            match self.window.poll() {
                Some(Event::Quit) => return Ok(Reply::Exit),
                Some(Event::Key {
                    code: 41,
                    down: true,
                    ..
                }) => return Ok(Reply::Cancelled),
                Some(e) => mask |= menu_key(&e),
                None => sleep(Duration::from_millis(5)),
            }
        }
        Ok(if mask == 0 {
            Reply::Cancelled
        } else {
            Reply::Submitted(mask)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suppress_repeat_on_actions() {
        let repeated = |code| {
            menu_key(&Event::Key {
                code,
                down: true,
                mods: 0,
                repeat: true,
            })
        };
        assert_eq!(repeated(40), 0);
        assert_eq!(repeated(82), UP);
        assert_eq!(menu_key(&Event::Gamepad(4)), MINUS);
    }
}
