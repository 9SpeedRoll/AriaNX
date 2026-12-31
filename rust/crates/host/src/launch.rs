use crate::{request::append_hex, Error, Request, Route, ServerInfo};
use alloc::string::String;
use core::fmt::Write;

/// The Remote Input app accepts Apollo metadata without requesting a display.
pub const APOLLO_REMOTE_INPUT_UUID: &str = "8CB5C136-DA67-4F99-B4A1-F9CD35005CF4";

#[derive(Default, Debug, Clone)]
pub struct LaunchOptions {
    pub app_id: i32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub client_refresh_rate_x100: u32,
    pub sops: bool,
    pub local_audio: bool,
    pub surround: bool,
    pub gamepad_mask: u32,
    /// The caller can send Rubylight's periodic FEC reports on this stream.
    pub report_fec: bool,
    pub apollo: Option<ApolloOptions>,
}

#[derive(Default, Debug, Clone)]
pub struct ApolloOptions {
    pub virtual_display: bool,
    pub app_uuid: String,
    pub width: u32,
    pub height: u32,
    pub refresh_rate: u32,
    pub scale_factor: u32,
}

impl LaunchOptions {
    fn mode_fps(&self, precise: bool) -> u32 {
        match self.client_refresh_rate_x100 {
            rate @ (2997 | 5994 | 11988) if precise => rate * 10,
            _ if self.fps == 0 || (self.sops && !precise && self.fps > 60) => 60,
            _ => self.fps,
        }
    }
}

impl Request {
    /// Supply a fresh key for every attempt. The stream engine needs the same
    /// bytes and an all-zero initial IV (rikeyid=0). Only pass trusted
    /// LiGetLaunchUrlQueryParameters output as common_query.
    pub fn launch(
        server: &ServerInfo,
        options: &LaunchOptions,
        key: &[u8; 16],
        common_query: &str,
        route: Route,
    ) -> Result<Self, Error> {
        if options.width == 0 || options.height == 0 {
            return Err(Error::InvalidField("resolution"));
        }
        if options.height >= 2160 && server.codec_mask == 0 {
            return Err(Error::Rejected("4K not supported"));
        }
        if !common_query.is_empty()
            && (!common_query.starts_with('&')
                || common_query
                    .bytes()
                    .any(|b| !b.is_ascii_graphic() || b == b'#'))
        {
            return Err(Error::InvalidField("launch query"));
        }
        let launch = server.current_game == 0;
        let mut request = Self::new(
            if launch { "launch" } else { "resume" },
            true,
            route.timeout(120000, 30000),
        );
        let path = &mut request.path;
        if launch {
            write!(path, "&appid={}", options.app_id).unwrap();
        }
        write!(
            path,
            "&mode={}x{}x{}",
            options.width,
            options.height,
            options.mode_fps(server.extended_launch())
        )
        .unwrap();
        if launch {
            write!(path, "&additionalStates=1&sops={}", u8::from(options.sops)).unwrap();
        }
        let audio = if options.surround {
            (0xFC << 16) + 6
        } else {
            (0x03 << 16) + 2
        };
        path.push_str("&rikey=");
        append_hex(path, key);
        write!(
            path,
            "&rikeyid=0&localAudioPlayMode={}&surroundAudioInfo={audio}",
            u8::from(options.local_audio)
        )
        .unwrap();
        if launch {
            let mask = options.gamepad_mask;
            write!(path, "&remoteControllersBitmap={mask}&gcmap={mask}").unwrap();
        }
        path.push_str(common_query);
        if options.report_fec && server.fec_control_v1 {
            path.push_str("&rlFecPercentage=auto");
        }
        if let Some(apollo) = options.apollo.as_ref().filter(|_| server.extended_launch()) {
            apollo.append_query(path, server)?;
        }
        Ok(request)
    }
}

impl ApolloOptions {
    fn append_query(&self, path: &mut String, server: &ServerInfo) -> Result<(), Error> {
        if self.virtual_display {
            if !server.virtual_display_capable {
                return Err(Error::Rejected(
                    "Virtual display launch control is unsupported",
                ));
            }
            if !server.virtual_display_driver_ready {
                return Err(Error::Rejected(
                    "The host virtual display driver is not ready",
                ));
            }
            path.push_str("&virtualDisplay=1");
        }
        if !self.app_uuid.is_empty() {
            path.push_str("&appuuid=");
            // The UUID originates on the host, so keep it inside a single parameter.
            for byte in self.app_uuid.bytes() {
                if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                    path.push(char::from(byte));
                } else {
                    write!(path, "%{byte:02X}").unwrap();
                }
            }
        }
        if self.width > 0 && self.height > 0 {
            write!(path, "&resolution={}x{}", self.width, self.height).unwrap();
        }
        if self.refresh_rate > 0 {
            write!(path, "&refreshRate={}", self.refresh_rate).unwrap();
        }
        let scale = if self.scale_factor > 0 {
            self.scale_factor
        } else {
            100
        };
        write!(path, "&scaleFactor={scale}").unwrap();
        Ok(())
    }
}
