use crate::{Error, MAX_RESPONSE_BYTES};
use alloc::{string::String, vec::Vec};
use roxmltree::{Document, Node, ParsingOptions};

pub(crate) fn response(xml: &str) -> Result<Document<'_>, Error> {
    if xml.len() > MAX_RESPONSE_BYTES {
        return Err(Error::ResponseTooLarge);
    }
    let doc = Document::parse_with_options(
        xml,
        ParsingOptions {
            nodes_limit: 128 * 1024,
            ..Default::default()
        },
    )
    .map_err(|_| Error::InvalidXml)?;
    let root = doc.root_element();
    if !root.has_tag_name("root") {
        return Err(Error::InvalidXml);
    }
    let code = root
        .attribute("status_code")
        .and_then(|v| v.parse().ok())
        .ok_or(Error::InvalidField("status_code"))?;
    if code != 200 {
        return Err(Error::Host {
            code,
            message: root.attribute("status_message").unwrap_or_default().into(),
        });
    }
    Ok(doc)
}

pub(crate) fn text(node: Node<'_, '_>) -> String {
    node.children()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect()
}

pub(crate) fn field(root: Node<'_, '_>, name: &str) -> String {
    root.children()
        .find(|n| n.has_tag_name(name))
        .map(text)
        .unwrap_or_default()
}

pub(crate) fn required(root: Node<'_, '_>, name: &'static str) -> Result<String, Error> {
    let value = field(root, name);
    if value.trim().is_empty() {
        Err(Error::InvalidField(name))
    } else {
        Ok(value)
    }
}

pub fn parse_status(xml: &str) -> Result<(), Error> {
    response(xml).map(|_| ())
}

pub fn parse_cancel(xml: &str) -> Result<(), Error> {
    let doc = response(xml)?;
    match required(doc.root_element(), "cancel")?.trim() {
        "1" => Ok(()),
        "0" => Err(Error::Rejected("The host refused to terminate the app.")),
        _ => Err(Error::InvalidField("cancel")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub id: i32,
    pub name: String,
    pub uuid: String,
    pub server_order: usize,
}

impl App {
    /// Resolve the complete authenticated list before filtering, sorting or
    /// paging it. Legacy hosts may omit UUIDs. A supplied UUID, like an ID,
    /// must refer to only one entry.
    pub fn unique(apps: &[Self], id: i32) -> Option<&Self> {
        let mut matches = apps.iter().filter(|app| app.id == id);
        let app = matches.next()?;
        if id <= 0 || app.name.trim().is_empty() || matches.next().is_some() {
            return None;
        }
        if !app.uuid.is_empty()
            && apps
                .iter()
                .any(|other| other.id != id && other.uuid == app.uuid)
        {
            return None;
        }
        Some(app)
    }

    /// Reordering changes the host's position, never the selected identity.
    pub fn resolve_in<'a>(&self, apps: &'a [Self]) -> Option<&'a Self> {
        Self::unique(apps, self.id).filter(|a| a.name == self.name && a.uuid == self.uuid)
    }
}

/// Preserve server order for Apollo command and app associations.
pub fn parse_app_list(xml: &str) -> Result<Vec<App>, Error> {
    let doc = response(xml)?;
    doc.root_element()
        .children()
        .filter(|n| n.has_tag_name("App"))
        .enumerate()
        .map(|(server_order, node)| {
            Ok(App {
                id: required(node, "ID")?
                    .trim()
                    .parse()
                    .map_err(|_| Error::InvalidField("ID"))?,
                name: required(node, "AppTitle")?,
                uuid: field(node, "UUID"),
                server_order,
            })
        })
        .collect()
}
