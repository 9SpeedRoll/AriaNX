use crate::ServerInfo;
use alloc::string::String;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandShortcut {
    Restart,
    ResetDisplay,
}

impl CommandShortcut {
    /// Recognize the names advertised by the host. Reset-display commands
    /// take precedence even when their names mention restarting the host.
    pub fn classify(name: &str) -> Option<Self> {
        let lower = name.to_ascii_lowercase();
        let display = lower.contains("display") || lower.contains("monitor");
        if (display && lower.contains("reset"))
            || lower.contains("display persistence")
            || lower.contains("display device persistence")
        {
            return Some(Self::ResetDisplay);
        }
        if (!display && (lower.contains("restart") || lower.contains("reboot")))
            || [
                "restart server",
                "restart apollo",
                "restart sunshine",
                "restart host",
                "restart service",
                "reboot server",
                "reboot host",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase))
        {
            return Some(Self::Restart);
        }
        None
    }
}

impl ServerInfo {
    /// The Apollo control packet uses a single zero-based byte. Never reorder
    /// this list or filter empty names, which would shift the command indices.
    pub fn commands(&self) -> &[String] {
        if !self.can_send_commands() {
            return &[];
        }
        &self.server_commands[..self.server_commands.len().min(usize::from(u8::MAX) + 1)]
    }

    /// Use this index with LiSendExecServerCmd, separate from keyboard shortcuts.
    pub fn command_shortcut(&self, shortcut: CommandShortcut) -> Option<u8> {
        let index = self
            .commands()
            .iter()
            .position(|name| CommandShortcut::classify(name) == Some(shortcut))?;
        index.try_into().ok()
    }

    /// Revalidate menu selections against the active host before dispatch.
    pub fn command_index(&self, selected: usize) -> Option<u8> {
        self.commands().get(selected)?;
        selected.try_into().ok()
    }
}
