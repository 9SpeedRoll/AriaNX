//! Prepare both halves of a GameStream launch from one immutable profile.
use crate::control::{Connected, Result, Transport};
use crate::pair::Cancellation;
use artemis_host::{ApolloOptions, App, HostKind, LaunchOptions, Route, ServerInfo};
use artemis_settings::{Profile, VideoCodec};
use artemis_stream as stream;

pub struct Launch<'a> {
    pub app: &'a App,
    pub profile: &'a Profile,
    pub screen: (i32, i32),
    pub controllers: usize,
    pub encrypted: bool,
}

/// Own the negotiated URL and options until the native handshake completes.
/// The Connected owner must also outlive playback to hold any relay lease.
pub struct Negotiated {
    pub session: artemis_host::Session,
    pub stream: stream::StreamOptions,
}

impl Launch<'_> {
    fn plan(
        &self,
        host: &ServerInfo,
        route: Route,
    ) -> Result<(LaunchOptions, stream::StreamOptions)> {
        // Older hosts advertise zero for baseline H.264. Keep the raw
        // value for host checks such as the separate 4K restriction.
        if host.codec_mask == 0 && self.profile.video_codec != VideoCodec::H264 {
            return Err("Host only advertised baseline H.264".into());
        }
        let mut key = [0; 16];
        getrandom::fill(&mut key).map_err(|_| "Stream key generation failed")?;
        let mut stream = stream::StreamOptions::new(key, [0; 16]);
        let p = self.profile;
        (stream.width, stream.height) = p.dimensions(self.screen.0, self.screen.1);
        stream.fps = p.fps;
        stream.refresh_rate_x100 = p.refresh_rate_x100();
        let display = p.apollo_display(&host.mac, self.screen);
        let virtual_mode = display
            .mode
            .filter(|_| self.app.uuid != artemis_host::APOLLO_REMOTE_INPUT_UUID);
        if let Some((width, height, fps)) = virtual_mode {
            stream.width = width;
            stream.height = height;
            stream.fps = fps;
            if p.client_refresh_rate_x100 <= 0 {
                stream.refresh_rate_x100 = fps * 100;
            }
        }
        stream.bitrate_kbps = p.bitrate_kbps;
        // Match the encoder's RTSP color range to the Switch renderer.
        stream.color_range = i32::from(p.force_full_range_video);
        stream.packet_size = p.resolved_packet_size();
        // Every in-app tunnel has a smaller MTU than Ethernet. Loopback also hides
        // the VPN from Moonlight, so its own remote cap does not apply.
        if route != Route::Direct {
            stream.packet_size = stream.packet_size.min(1024);
        }
        let surround = p.stream_audio_configuration == 1;
        if surround {
            stream.audio_configuration = stream::SURROUND_51;
        }
        stream.encryption = match (self.encrypted, host.is_sunshine()) {
            (false, _) => 0,
            (true, true) => u32::MAX,
            (true, false) => 2,
        };
        // Both current renderers output SDR. Never request a 10-bit stream
        // solely because a profile saved on a different device asks for HDR.
        use artemis_video::hdr::{Main10, DEKO3D_HDR};
        let hdr = Main10::for_stream(
            p.request_hdr,
            host.kind == HostKind::Vibepollo,
            host.codec_mask,
            DEKO3D_HDR,
        );
        stream.video_formats = match p.video_codec {
            VideoCodec::H264 => stream::H264,
            VideoCodec::H265 => stream::HEVC | if hdr.hevc { stream::HEVC_MAIN10 } else { 0 },
            VideoCodec::Av1 => stream::AV1 | if hdr.av1 { stream::AV1_MAIN10 } else { 0 },
        };
        stream.validate()?;
        let options = LaunchOptions {
            app_id: self.app.id,
            width: stream.width as u32,
            height: stream.height as u32,
            fps: stream.fps as u32,
            client_refresh_rate_x100: stream.refresh_rate_x100 as u32,
            sops: p.sops,
            local_audio: p.play_audio_on_pc,
            surround,
            gamepad_mask: artemis_input::launch_mask(self.controllers).into(),
            report_fec: false,
            apollo: host.extended_launch().then(|| {
                let (width, height, refresh) = display.mode.unwrap_or_default();
                ApolloOptions {
                    virtual_display: virtual_mode.is_some(),
                    app_uuid: self.app.uuid.clone(),
                    width: width as u32,
                    height: height as u32,
                    refresh_rate: refresh as u32,
                    scale_factor: display.scale_factor,
                }
            }),
        };
        Ok((options, stream))
    }
}

impl<T: Transport> Connected<T> {
    pub fn negotiate(
        &mut self,
        launch: &Launch<'_>,
        query: &str,
        cancel: &Cancellation,
    ) -> Result<Negotiated> {
        self.negotiate_with(launch, query, cancel, false, || {})
    }

    pub(crate) fn negotiate_with(
        &mut self,
        launch: &Launch<'_>,
        query: &str,
        cancel: &Cancellation,
        report_fec: bool,
        accepted: impl FnOnce(),
    ) -> Result<Negotiated> {
        cancel.check()?;
        let app_uuid = self.revalidate_launch(launch.app.id, Some(launch.app), None, cancel)?;
        let (mut options, stream) = launch.plan(self.info(), self.route())?;
        options.report_fec = report_fec;
        let session = self.issue_launch(
            &options,
            app_uuid,
            &stream.input_key,
            query,
            cancel,
            accepted,
        )?;
        cancel.check()?;
        Ok(Negotiated { session, stream })
    }

    pub fn stream_server<'a>(
        &'a self,
        session: &'a artemis_host::Session,
    ) -> stream::ServerInfo<'a> {
        let info = self.info();
        stream::ServerInfo {
            address: self.stream_address(),
            app_version: &info.app_version,
            gfe_version: (!info.gfe_version.is_empty()).then_some(&info.gfe_version),
            session_url: session.url.as_deref(),
            // common-c requires a nonzero SCM mask even for legacy hosts.
            codec_modes: info.codec_mask.max(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_host::parse_server_info;

    #[test]
    fn legacy_zero_mask_means_h264_only_and_a_missing_field_is_still_invalid() {
        let xml = include_str!("../../host/tests/server.xml");
        assert!(parse_server_info(&xml.replace("ServerCodecModeSupport", "OtherField")).is_err());
        let mut host = parse_server_info(xml).unwrap();
        host.codec_mask = 0;
        let app = App {
            id: 1,
            name: "Desktop".into(),
            uuid: String::new(),
            server_order: 0,
        };
        for video_codec in [VideoCodec::H264, VideoCodec::H265, VideoCodec::Av1] {
            let profile = Profile {
                video_codec,
                ..Default::default()
            };
            let launch = Launch {
                app: &app,
                profile: &profile,
                screen: (1280, 720),
                controllers: 1,
                encrypted: true,
            };
            let result = launch.plan(&host, Route::Direct);
            if video_codec == VideoCodec::H264 {
                assert_eq!(result.unwrap().1.video_formats, stream::H264);
            } else {
                assert!(result.is_err());
            }
            assert_eq!(host.codec_mask, 0);
        }
    }

    #[test]
    fn paired_options_share_even_resolution_precise_fps_audio_and_color_range() {
        let mut host = parse_server_info(include_str!("../../host/tests/server.xml")).unwrap();
        let p = Profile {
            resolution_height: -1,
            native_resolution_scale: 100,
            fps: 60,
            client_refresh_rate_x100: 5994,
            video_codec: VideoCodec::H265,
            request_hdr: true,
            packet_size: 1392,
            stream_audio_configuration: 1,
            ..Default::default()
        };
        let app = App {
            id: 5,
            name: "Test".into(),
            uuid: "abcd".into(),
            server_order: 0,
        };
        let launch = Launch {
            app: &app,
            profile: &p,
            screen: (1919, 1079),
            controllers: 2,
            encrypted: true,
        };
        let (http, native) = launch.plan(&host, Route::NetBird).unwrap();
        assert_eq!(
            (http.width, http.height, http.gamepad_mask),
            (1920, 1080, 3)
        );
        assert_eq!(native.width, http.width as i32);
        assert_eq!(native.height, http.height as i32);
        assert_eq!(native.refresh_rate_x100, 5994);
        assert_eq!(native.packet_size, 1024);
        assert_eq!(native.audio_configuration, stream::SURROUND_51);
        assert!(http.surround);
        assert_eq!(native.encryption, u32::MAX);
        assert_eq!(native.input_iv, [0; 16]);
        assert_eq!(native.video_formats, stream::HEVC);
        host.kind = HostKind::Vibepollo;
        host.codec_mask |= 0x0200;
        let (vibe, retry) = launch.plan(&host, Route::Direct).unwrap();
        assert!(retry.input_key != native.input_key);
        assert_eq!(retry.video_formats, stream::HEVC);
        assert!(p.request_hdr);
        assert_eq!(vibe.apollo.unwrap().app_uuid, app.uuid);
        assert_eq!(native.color_range, 0);
        assert_eq!(retry.color_range, 0);

        let full = Profile {
            force_full_range_video: true,
            ..p.clone()
        };
        let launch = Launch {
            profile: &full,
            ..launch
        };
        for route in [Route::Direct, Route::Loopback, Route::NetBird] {
            let (_, native) = launch.plan(&host, route).unwrap();
            assert_eq!(native.color_range, 1);
            // The profile requests 1392.
            let size = if route == Route::Direct { 1392 } else { 1024 };
            assert_eq!(native.packet_size, size);
            let small = Profile {
                packet_size: 512,
                ..full.clone()
            };
            let launch = Launch {
                profile: &small,
                ..launch
            };
            let (_, native) = launch.plan(&host, route).unwrap();
            assert_eq!(native.packet_size, 512);
        }
    }
}
