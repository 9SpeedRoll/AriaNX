use super::{io, mpsc, Logging, Receiver};
use artemis_diagnostics::{Issue, Preview, Request, Response, UploadDecision};
use artemis_host_ui::keys::{B, DOWN, L, LEFT, PLUS, R, RIGHT, UP, X};
use artemis_ui::Field;
use std::time::Duration;

const WIDTH: usize = 76;
const ROWS: usize = 19;
const HOME: &str = "\x1b[2J\x1b[H";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LogFile {
    Stream,
    Vpn,
}

pub struct Review(pub(super) Preview);

impl Review {
    pub(super) fn new(snapshot: Preview) -> Self {
        Self(snapshot)
    }

    #[cfg(all(feature = "switch-tls", any(test, target_os = "horizon")))]
    pub(crate) fn can_publish(&self) -> bool {
        self.0.can_publish()
    }

    pub fn title(&self) -> &str {
        self.0.title()
    }

    /// Always review both sections before offering to publish a combined issue.
    pub fn body(&self) -> &str {
        self.0.body()
    }

    /// Only the two current logs can be selected. The diagnostics crate strips
    /// backticks from log input, so log content cannot forge a section boundary.
    pub fn text(&self, file: LogFile) -> io::Result<&str> {
        let invalid = io::ErrorKind::InvalidData;
        let (stream, vpn) = self
            .body()
            .strip_prefix("## stream_diag.log (tail)\n\x60\x60\x60text\n")
            .and_then(|body| body.strip_suffix("\n\x60\x60\x60\n"))
            .and_then(|body| {
                body.split_once("\n\x60\x60\x60\n\n## vpn.log (tail)\n\x60\x60\x60text\n")
            })
            .ok_or(invalid)?;
        Ok(match file {
            LogFile::Stream => stream,
            LogFile::Vpn => vpn,
        })
    }

    /// Front ends must obtain separate explicit consent for this exact snapshot.
    /// The paired GameStream transport cannot authenticate a public issue API.
    /// This injected transport never falls back to the Switch publisher.
    pub fn upload(
        self,
        decision: UploadDecision,
        publisher: Option<&mut dyn FnMut(Request) -> io::Result<Response>>,
    ) -> io::Result<Option<Issue>> {
        if matches!(decision, UploadDecision::Cancel) {
            return Ok(None);
        }
        let send = publisher.ok_or(io::ErrorKind::Unsupported)?;
        self.0.submit(decision, send).map_err(io::Error::other)
    }
}

fn wait<T>(rx: Receiver<io::Result<T>>, poll: &mut impl FnMut() -> u64) -> io::Result<Option<T>> {
    loop {
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok(result) => return result.map(Some),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::ErrorKind::BrokenPipe.into())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if poll() == u64::MAX {
                    return Ok(None);
                }
            }
        }
    }
}

// Emit only printable console text. Escape non-ASCII instead of letting
// bidi controls or terminal escape sequences alter the review or prompts.
fn lines(text: &str) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        for ch in line.chars() {
            if ch.is_ascii_graphic() || ch == ' ' {
                row.push(ch);
            } else {
                row.extend(ch.escape_unicode());
            }
            if row.len() >= WIDTH {
                rows.push(row.drain(..WIDTH).collect());
            }
        }
        if !row.is_empty() || line.is_empty() {
            rows.push(row);
        }
    }
    rows
}

impl Logging {
    /// Called for Effect::Action(UploadLogs | ClearLogs). Supply logical button
    /// edges (including swaps), u64::MAX on exit, and a console text renderer.
    /// Returns false only for applet exit. No job outlives the logger.
    pub fn action(
        &mut self,
        field: Field,
        version: &str,
        mut poll: impl FnMut() -> u64,
        mut show: impl FnMut(&str),
    ) -> io::Result<bool> {
        match field {
            Field::ClearLogs => {
                show(&format!("{HOME}Delete stream and VPN logs and both backups?\n\
                    Recording preferences will stay unchanged.\n\nB  Cancel    X  Delete local logs\n"));
                loop {
                    let keys = poll();
                    if keys == u64::MAX {
                        return Ok(false);
                    }
                    if keys & (B | PLUS) != 0 {
                        return Ok(true);
                    }
                    // Ignore repeated Accept and ambiguous simultaneous presses.
                    if keys == X {
                        break;
                    }
                }
                show(&format!("{HOME}Clearing local logs...\n"));
                if wait(self.clear_confirmed_job()?, &mut poll)?.is_none() {
                    return Ok(false);
                }
                show(&format!("{HOME}Local logs cleared.\n\nB  Back\n"));
                loop {
                    let keys = poll();
                    if keys & (B | PLUS) != 0 {
                        return Ok(keys != u64::MAX);
                    }
                }
            }
            Field::UploadLogs => {
                show(&format!("{HOME}Preparing local preview...\n"));
                let Some(review) = wait(self.review_job(version)?, &mut poll)? else {
                    return Ok(false);
                };
                let mut file = LogFile::Stream;
                let mut rows = lines(review.text(file)?);
                let mut page = 0usize;
                loop {
                    let name = if file == LogFile::Stream {
                        "stream_diag.log"
                    } else {
                        "vpn.log"
                    };
                    let total = rows.len().div_ceil(ROWS);
                    let start = page * ROWS;
                    let body = rows[start..(start + ROWS).min(rows.len())].join("\n");
                    show(&format!(
                        "{HOME}{}   {name}   {}/{}\nUpload unavailable in this viewer. Nothing has been sent.\n\
                         L/R  Switch log    Up/Down  Page    B  Back\n\n{body}\n",
                        review.title(), page+1, total
                    ));
                    let keys = loop {
                        let k = poll();
                        if k != 0 {
                            break k;
                        }
                    };
                    if keys == u64::MAX {
                        return Ok(false);
                    }
                    if keys & (B | PLUS) != 0 {
                        return Ok(true);
                    }
                    if keys & (L | R | LEFT | RIGHT) != 0 {
                        file = if file == LogFile::Stream {
                            LogFile::Vpn
                        } else {
                            LogFile::Stream
                        };
                        rows = lines(review.text(file)?);
                        page = 0;
                    } else if keys & UP != 0 {
                        page = page.saturating_sub(1);
                    } else if keys & DOWN != 0 {
                        page = (page + 1).min(total - 1);
                    }
                }
            }
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}
