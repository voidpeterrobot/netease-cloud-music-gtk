//
// output.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//

use gst::prelude::*;
use gstreamer as gst;
use gtk::glib;
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, OnceLock},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputMode {
    #[default]
    Auto,
    Direct,
}

impl OutputMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Direct => "direct",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim() {
            "direct" => Self::Direct,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlsaDevice {
    pub id: String,
    pub card: u32,
    pub device: u32,
    pub card_name: String,
    pub device_name: String,
}

impl AlsaDevice {
    pub fn label(&self) -> String {
        if self.card_name.is_empty() {
            self.device_name.clone()
        } else if self.device_name.is_empty() || self.device_name == self.card_name {
            self.card_name.clone()
        } else {
            format!("{} · {}", self.card_name, self.device_name)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFormat {
    pub rate: u32,
    pub bits: u16,
    pub channels: u16,
    pub format: String,
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} Hz", self.rate)?;
        if self.bits > 0 {
            write!(f, " · {} bit", self.bits)?;
        }
        write!(f, " · {} ch · {}", self.channels, self.format)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProblem {
    Busy,
    Unavailable,
}

// 从 /proc/asound 读取播放设备列表，避免枚举时占用声卡
pub fn enumerate_devices() -> Vec<AlsaDevice> {
    if !cfg!(target_os = "linux")
        || !Path::new("/dev/snd").is_dir()
        || gst::ElementFactory::find("alsasink").is_none()
    {
        return Vec::new();
    }
    let pcm = fs::read_to_string("/proc/asound/pcm").unwrap_or_default();
    let cards = fs::read_to_string("/proc/asound/cards").unwrap_or_default();
    devices_from_proc(&pcm, &cards)
}

// ALSA 直连输出使用 hw 设备，能否同时播放多个音频流取决于声卡和驱动
pub fn build_alsa_sink(device: &str) -> Option<gst::Element> {
    build_alsa_sink_from(&enumerate_devices(), device)
}

fn build_alsa_sink_from(devices: &[AlsaDevice], device: &str) -> Option<gst::Element> {
    if !devices.iter().any(|d| d.id == device) {
        return None;
    }
    gst::ElementFactory::make("alsasink")
        .property("device", device)
        .property("buffer-time", 200_000i64) // 微秒
        .build()
        .ok()
}

// 在 GstPlay 将错误包装成 PlayError 前记录当前输出设备的错误
#[derive(Debug)]
pub struct DirectOutput {
    pub sink: gst::Element,
    pub device: String,
    pub uri: String,
    problem: Arc<OnceLock<DeviceProblem>>,
    bus: gst::Bus,
    handler: Option<glib::SignalHandlerId>,
}

impl DirectOutput {
    pub fn new(pipeline: &gst::Element, sink: gst::Element, device: String, uri: String) -> Self {
        let bus = pipeline.bus().unwrap();
        let problem = Arc::new(OnceLock::new());
        let failure = problem.clone();
        let output = sink.clone();
        bus.enable_sync_message_emission();
        let handler = bus.connect_sync_message(Some("error"), move |_, msg| {
            if let gst::MessageView::Error(err) = msg.view()
                && msg.src() == Some(output.upcast_ref())
            {
                let _ = failure.set(if err.error().matches(gst::ResourceError::Busy) {
                    DeviceProblem::Busy
                } else {
                    DeviceProblem::Unavailable
                });
            }
        });
        pipeline.set_property("audio-sink", &sink);
        Self {
            sink,
            device,
            uri,
            problem,
            bus,
            handler: Some(handler),
        }
    }

    pub fn problem(&self) -> Option<DeviceProblem> {
        self.problem.get().copied()
    }
}

impl Drop for DirectOutput {
    fn drop(&mut self) {
        if let Some(handler) = self.handler.take() {
            self.bus.disconnect(handler);
            self.bus.disable_sync_message_emission();
        }
    }
}

pub fn restore_default_sink(pipeline: &gst::Element) {
    let empty = glib::Value::from_type(gst::Element::static_type());
    pipeline.set_property_from_value("audio-sink", &empty);
}

pub fn negotiated_format(sink: &gst::Element) -> Option<OutputFormat> {
    let pad = sink.static_pad("sink")?;
    let caps = pad.current_caps()?;
    let structure = caps.structure(0)?;

    let rate = structure.get::<i32>("rate").ok()?;
    let channels = structure.get::<i32>("channels").ok()?;
    let format = structure.get::<String>("format").ok()?;
    let bits = structure
        .get::<i32>("depth")
        .map(|depth| depth.clamp(0, i32::from(u16::MAX)) as u16)
        .unwrap_or_else(|_| bits_from_format_name(&format));

    Some(OutputFormat {
        rate: rate.max(0) as u32,
        bits,
        channels: channels.max(0) as u16,
        format,
    })
}

// S24_32LE 使用 32 位存储，每个采样的有效位深为 24 位
fn bits_from_format_name(name: &str) -> u16 {
    name.strip_prefix(['S', 'U', 'F'])
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_default()
}

fn parse_cards(text: &str) -> HashMap<u32, (String, String)> {
    let mut cards = HashMap::new();
    for line in text.lines() {
        // 7 [TestCard       ]: Driver - Test Output
        let Some(open) = line.find('[') else {
            continue;
        };
        let Some(close) = line.find(']') else {
            continue;
        };
        if close <= open {
            continue;
        }
        let Ok(index) = line[..open].trim().parse::<u32>() else {
            continue;
        };
        let card_id = line[open + 1..close].trim().to_string();
        let rest = line[close + 1..].trim().trim_start_matches(':').trim();
        let card_name = rest
            .split_once(" - ")
            .map(|(_, name)| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| card_id.clone());
        cards.insert(index, (card_id, card_name));
    }
    cards
}

fn parse_pcm(text: &str) -> Vec<(u32, u32, String, String)> {
    let mut devices = Vec::new();
    for line in text.lines() {
        // 07-02: PCM : Line Out : playback 1
        let Some((prefix, rest)) = line.split_once(':') else {
            continue;
        };
        let Some((card, device)) = prefix.split_once('-') else {
            continue;
        };
        let (Ok(card), Ok(device)) = (card.trim().parse::<u32>(), device.trim().parse::<u32>())
        else {
            continue;
        };
        let fields: Vec<&str> = rest.split(':').map(str::trim).collect();
        if fields.len() < 3
            || !fields[2..]
                .iter()
                .any(|field| field.starts_with("playback "))
        {
            continue;
        }
        devices.push((card, device, fields[0].to_string(), fields[1].to_string()));
    }
    devices
}

fn devices_from_proc(pcm: &str, cards: &str) -> Vec<AlsaDevice> {
    let cards = parse_cards(cards);
    let mut devices: Vec<AlsaDevice> = parse_pcm(pcm)
        .into_iter()
        .map(|(card, device, name, subdevice)| {
            let (card_id, card_name) = cards.get(&card).cloned().unwrap_or_default();
            // 重启后声卡序号可能变化，优先使用声卡标识
            let id = if card_id.is_empty() {
                format!("hw:{card},{device}")
            } else {
                format!("hw:CARD={card_id},DEV={device}")
            };
            AlsaDevice {
                id,
                card,
                device,
                card_name: if card_name.is_empty() {
                    name.clone()
                } else {
                    card_name
                },
                device_name: if subdevice.is_empty() {
                    name
                } else {
                    subdevice
                },
            }
        })
        .collect();
    devices.sort_by_key(|device| (device.card, device.device));
    devices
}

// 首次运行前用 meson setup build 生成配置，再执行 cargo test audio::output
#[cfg(test)]
mod tests {
    use super::*;

    // 模拟 /proc/asound 数据，不依赖本机声卡名称、编号或排列顺序。
    const CARDS: &str = "\
 7 [TestCard       ]: Driver - Test Output
                      controller description
 3 [Duplex         ]: Driver - Test Duplex
";

    const PCM: &str = "\
07-02: PCM : Line Out : playback 1
03-05: Duplex : Duplex : playback 1 : capture 1
07-01: Input : Mic : capture 1
";

    #[test]
    fn parses_cards() {
        let cards = parse_cards(CARDS);
        assert_eq!(
            cards.get(&7),
            Some(&("TestCard".to_string(), "Test Output".to_string()))
        );
        assert_eq!(
            cards.get(&3),
            Some(&("Duplex".to_string(), "Test Duplex".to_string()))
        );
    }

    #[test]
    fn parses_playback_pcms_only() {
        let devices = parse_pcm(PCM);
        assert_eq!(
            devices,
            vec![
                (7, 2, "PCM".to_string(), "Line Out".to_string()),
                (3, 5, "Duplex".to_string(), "Duplex".to_string()),
            ]
        );
    }

    #[test]
    fn builds_stable_device_ids_and_names() {
        for card in [0, 7, 23] {
            let cards = format!("{card} [TestCard]: Driver - Test Output");
            let pcm = format!("{card:02}-02: PCM : Line Out : playback 1");
            let devices = devices_from_proc(&pcm, &cards);
            assert_eq!(devices.len(), 1);
            assert_eq!(devices[0].id, "hw:CARD=TestCard,DEV=2");
            assert_eq!(devices[0].label(), "Test Output · Line Out");

            let orphan = devices_from_proc(&pcm, "");
            assert_eq!(orphan[0].id, format!("hw:{card},2"));
            assert_eq!(orphan[0].card_name, "PCM");
        }
    }

    #[test]
    fn labels_avoid_duplicated_names() {
        let device = AlsaDevice {
            id: "hw:0,0".to_string(),
            card: 0,
            device: 0,
            card_name: "Test Output".to_string(),
            device_name: "Test Output".to_string(),
        };
        assert_eq!(device.label(), "Test Output");
    }

    #[test]
    fn maps_format_names_to_bit_depths() {
        assert_eq!(bits_from_format_name("S16LE"), 16);
        assert_eq!(bits_from_format_name("S24LE"), 24);
        assert_eq!(bits_from_format_name("S24_32LE"), 24);
        assert_eq!(bits_from_format_name("S24_32BE"), 24);
        assert_eq!(bits_from_format_name("S32LE"), 32);
        assert_eq!(bits_from_format_name("F32LE"), 32);
        assert_eq!(bits_from_format_name("U8"), 8);
        assert_eq!(bits_from_format_name("UNKNOWN"), 0);
    }

    #[test]
    fn mode_round_trips_through_strings() {
        for mode in [OutputMode::Auto, OutputMode::Direct] {
            assert_eq!(OutputMode::from_str(mode.as_str()), mode);
        }
        assert_eq!(OutputMode::from_str("garbage"), OutputMode::Auto);
    }

    #[test]
    fn formats_are_rendered_for_the_ui() {
        let format = OutputFormat {
            rate: 96_000,
            bits: 24,
            channels: 2,
            format: "S24LE".to_string(),
        };
        assert_eq!(format.to_string(), "96000 Hz · 24 bit · 2 ch · S24LE");
    }

    #[test]
    fn sparse_devices_and_missing_cards() {
        let pcm = "12-04: HDMI : Display : playback 2\n\
                   bad line\n\
                   05-00: Mic : Input : capture 1\n\
                   01-02: Codec : Line : capture 1 : playback 1\n\
                   12-00: HDMI : Display : playback 1";
        let devices = devices_from_proc(pcm, "12 [HDMI]: HDMI - Display");
        let ids: Vec<_> = devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["hw:1,2", "hw:CARD=HDMI,DEV=0", "hw:CARD=HDMI,DEV=4"]);
        assert_eq!(devices[0].card_name, "Codec");
        assert!(devices_from_proc("", "").is_empty());
    }

    #[test]
    fn selects_only_playback_devices_from_the_current_list() {
        gst::init().unwrap();
        let devices = devices_from_proc(PCM, CARDS);
        assert!(build_alsa_sink_from(&[], "hw:CARD=TestCard,DEV=2").is_none());
        assert!(build_alsa_sink_from(&devices, "hw:CARD=TestCard,DEV=1").is_none());
        if gst::ElementFactory::find("alsasink").is_some() {
            for id in ["hw:CARD=TestCard,DEV=2", "hw:CARD=Duplex,DEV=5"] {
                let sink = build_alsa_sink_from(&devices, id).unwrap();
                assert_eq!(sink.property::<String>("device"), id);
            }
        }
    }

    // 在内存中生成两秒静音 WAV
    fn silence(rate: u32) -> String {
        let size = rate * 4 * 2;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + size).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 4).to_le_bytes());
        wav.extend(b"\x04\0\x10\0data");
        wav.extend(size.to_le_bytes());
        wav.resize(44 + size as usize, 0);
        format!("data:audio/wav;base64,{}", glib::base64_encode(&wav))
    }

    fn check_output(
        sink: gst::Element,
        rate: u32,
        failure: Option<DeviceProblem>,
    ) -> Result<(), &'static str> {
        use gstreamer_play::{Play, PlaySignalAdapter, PlayState, PlayVideoRenderer};
        use std::sync::mpsc;
        use std::time::Duration;

        // 同步信号在 GstPlay 的回调中发出。等本次回调完成后再通知测试线程，
        // 避免收到 Stopped 或错误后，在 GstPlay 清理媒体信息时释放播放器。
        fn notify_after_dispatch<T: Send + 'static>(sender: &mpsc::Sender<T>, event: T) {
            let sender = sender.clone();
            glib::MainContext::ref_thread_default().spawn(async move {
                let _ = sender.send(event);
            });
        }

        let player = Play::new(None::<PlayVideoRenderer>);
        let pipeline = player.pipeline();
        let output = DirectOutput::new(&pipeline, sink, String::new(), silence(rate));
        let adapter = PlaySignalAdapter::new_sync_emit(&player);
        let (tx, rx) = mpsc::channel();
        let (stopped, stop_rx) = mpsc::channel();
        let playing = tx.clone();
        adapter.connect_state_changed(move |_, state| {
            if state == PlayState::Playing {
                notify_after_dispatch(&playing, Ok(()));
            } else if state == PlayState::Stopped {
                notify_after_dispatch(&stopped, ());
            }
        });
        adapter.connect_error(move |_, _, _| {
            // GStreamer 错误文本可能包含本机设备标识。
            notify_after_dispatch(&tx, Err("Playback failed"));
        });
        player.set_uri(Some(&output.uri));
        player.play();
        let timeout = Duration::from_secs(10);
        rx.recv_timeout(timeout)
            .map_err(|_| "Playback timed out")??;
        let format = negotiated_format(&output.sink).unwrap();
        if let Some(expected) = failure {
            assert_eq!(format.rate, rate);
            let code = match expected {
                DeviceProblem::Busy => gst::ResourceError::Busy,
                DeviceProblem::Unavailable => gst::ResourceError::Write,
            };
            output
                .sink
                .post_message(
                    gst::message::Error::builder(code, "test")
                        .src(&output.sink)
                        .build(),
                )
                .unwrap();
            rx.recv_timeout(timeout).unwrap().unwrap_err();
            assert_eq!(output.problem(), Some(expected));
        } else {
            assert!(format.rate > 0 && format.channels > 0);
        }
        player.stop();
        stop_rx.recv_timeout(timeout).unwrap();
        restore_default_sink(&pipeline);
        // playbin3 在 READY 状态下仍可能返回旧设备
        pipeline.set_state(gst::State::Null).unwrap();
        assert!(
            pipeline
                .property::<Option<gst::Element>>("audio-sink")
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn gst_play_negotiates_output_and_preserves_sink_errors() {
        gst::init().unwrap();
        for (rate, problem) in [
            (44_100, None),
            (44_100, Some(DeviceProblem::Busy)),
            (48_000, Some(DeviceProblem::Unavailable)),
        ] {
            let sink = gst::ElementFactory::make("fakesink")
                .property("sync", true)
                .build()
                .unwrap();
            check_output(sink, rate, problem).unwrap();
        }
    }

    #[test]
    fn source_errors_do_not_disable_output() {
        gst::init().unwrap();
        let pipeline = gst::ElementFactory::make("playbin3").build().unwrap();
        let sink = gst::ElementFactory::make("fakesink").build().unwrap();
        let output = DirectOutput::new(&pipeline, sink, String::new(), String::new());
        let source = gst::ElementFactory::make("filesrc").build().unwrap();
        pipeline
            .bus()
            .unwrap()
            .post(
                gst::message::Error::builder(gst::ResourceError::NotFound, "test")
                    .src(&source)
                    .build(),
            )
            .unwrap();
        assert_eq!(output.problem(), None);
    }

    // 默认仅检查所有可用输出的配置，不打开声卡。显式指定首选项中的设备标识
    // 或 all 时才播放静音音频，例如 NCM_TEST_DEVICE=all cargo test alsa_playback。
    #[test]
    fn alsa_playback() {
        gst::init().unwrap();
        let devices = enumerate_devices();
        assert!(build_alsa_sink_from(&devices, "").is_none());
        let selected = std::env::var("NCM_TEST_DEVICE").unwrap_or_default();
        let mut playback = None;
        for device in &devices {
            let sink =
                build_alsa_sink_from(&devices, &device.id).expect("Cannot configure ALSA sink");
            assert!(sink.property::<String>("device") == device.id);
            if selected == "all" || selected == device.id {
                let rate = std::env::var("NCM_TEST_RATE").map_or(48_000, |s| s.parse().unwrap());
                assert!((8_000..=384_000).contains(&rate));
                // 单个输出被占用或断开时，继续检查其余设备，最后报告错误。
                let result = check_output(sink, rate, None);
                if playback.is_none() || result.is_err() {
                    playback = Some(result);
                }
            }
        }
        if !selected.is_empty() {
            playback.expect("No matching ALSA playback device").unwrap();
        }
    }
}
