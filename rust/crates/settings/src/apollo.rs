//! Read-only compatibility with ApolloHostOptionsStore schema 2. Host options
//! are independent of the editable profile and are never exported with it.
use crate::{stable_host_profile_key, storage, CustomResolution, Profile};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, sync::Arc};

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Off,
    Current,
    Fixed(i32, i32),
}

#[derive(Clone, Debug, PartialEq)]
struct Options {
    target: Target,
    refresh: i32,
    scale: u32,
}

impl Options {
    fn parse(item: &Value) -> Self {
        let integer = |key: &str, default| {
            item[key]
                .as_i64()
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(default)
        };
        let target = match item["target"].as_str() {
            Some("current-profile") => Target::Current,
            Some("handheld") => Target::Fixed(1280, 720),
            Some("docked") => Target::Fixed(1920, 1080),
            Some("portrait-handheld") => Target::Fixed(720, 1280),
            Some("portrait-docked") => Target::Fixed(1080, 1920),
            Some("custom") => Target::Fixed(integer("width", 1280), integer("height", 720)),
            _ => Target::Off,
        };
        Self {
            target,
            refresh: integer("refresh_rate", 60).clamp(30, crate::limits().max_fps as _),
            scale: match integer("scale_factor", 100) {
                scale @ (50 | 75 | 100 | 125 | 150) => scale as u32,
                _ => 100,
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Hosts(Arc<BTreeMap<String, Options>>);

impl Hosts {
    pub fn load(home: &Path) -> Self {
        let Ok(Some(doc)) = storage::read(&home.join("artemis_apollo_hosts.json")) else {
            return Self::default();
        };
        let Some(hosts) = doc["hosts"]
            .as_object()
            .filter(|_| doc["schema_version"].as_i64() == Some(2))
        else {
            return Self::default();
        };
        Self(Arc::new(
            hosts
                .iter()
                .filter(|(key, item)| !key.is_empty() && item.is_object())
                .map(|(key, item)| (key.clone(), Options::parse(item)))
                .collect(),
        ))
    }

    pub fn for_host(&self, key: &str, named: bool) -> ApolloLaunch {
        if self.0.is_empty() || key.is_empty() {
            return ApolloLaunch::default();
        }
        // The server MAC becomes available only after authenticated refresh.
        ApolloLaunch(Some(Arc::new(Binding {
            hosts: self.clone(),
            key: key.into(),
            named,
        })))
    }
}

#[derive(Debug, PartialEq)]
struct Binding {
    hosts: Hosts,
    key: String,
    named: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApolloLaunch(Option<Arc<Binding>>);

#[derive(Debug, PartialEq)]
pub struct ApolloDisplay {
    /// Width, height and refresh rate. Off still carries a scale factor.
    pub mode: Option<(i32, i32, i32)>,
    pub scale_factor: u32,
}

impl Profile {
    pub fn apollo_display(&self, server_mac: &str, screen: (i32, i32)) -> ApolloDisplay {
        let selected = self.apollo.0.as_ref().and_then(|binding| {
            let key = stable_host_profile_key(&binding.key, server_mac, &binding.key);
            binding
                .hosts
                .0
                .get(key)
                .map(|options| (binding.named, options))
        });
        let Some((named, options)) = selected else {
            return ApolloDisplay {
                mode: None,
                scale_factor: 100,
            };
        };
        // StreamingView uses the named preset first, then custom dimensions,
        // then the global preset. Native uses the unscaled window size.
        let dimensions = match options.target {
            Target::Off => None,
            Target::Fixed(w, h) => Some((w, h)),
            Target::Current if named && self.resolution_height > 0 => {
                Some((self.resolution_width(), self.resolution_height))
            }
            Target::Current if self.custom_resolution_enabled => {
                Some((self.custom_width, self.custom_height))
            }
            Target::Current if self.resolution_height > 0 => {
                Some((self.resolution_width(), self.resolution_height))
            }
            Target::Current => Some(screen),
        };
        let mode = dimensions.map(|(width, height)| {
            // Apollo rounds odd dimensions down, independently of normal
            // stream setup, which rounds YUV dimensions up.
            let size = CustomResolution {
                width,
                height,
                custom_resolution_enabled: true,
            }
            .normalized();
            (size.width & !1, size.height & !1, options.refresh)
        });
        ApolloDisplay {
            mode,
            scale_factor: options.scale,
        }
    }
}
