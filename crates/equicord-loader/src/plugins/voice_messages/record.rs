use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::utils::process;

#[derive(Clone)]
pub(crate) struct Recorder(Arc<Mutex<State>>);

struct Device {
    name: String,
    input: String,
}

enum State {
    Loading,
    Devices(Vec<Device>, u64, Option<String>),
    Recording { start: Instant, last_poll: Instant },
    Finishing,
    Ready(Value),
    Error(&'static str),
}

impl Recorder {
    pub(crate) fn open() -> Self {
        let channel = crate::plugin_api::extensions::live_context().channel_id;
        let user = crate::api::state::current_user_id();
        let state = Arc::new(Mutex::new(State::Loading));
        let pending = Arc::downgrade(&state);
        std::thread::spawn(move || {
            let result = match crate::utils::find_ffmpeg() {
                None => State::Error("Install FFmpeg to record voice messages."),
                Some(ffmpeg) => match devices(Command::new(ffmpeg)) {
                    Ok(inputs) if !inputs.is_empty() => State::Devices(inputs, channel, user),
                    _ => State::Error("No microphone found."),
                },
            };
            if let Some(state) = pending.upgrade() {
                *state.lock().unwrap_or_else(|e| e.into_inner()) = result;
            }
        });
        Self(state)
    }

    pub(crate) fn click(&self, action: &str) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if action == "record-stop" && matches!(*state, State::Recording { .. }) {
            *state = State::Finishing;
            return;
        }
        let State::Devices(devices, channel, user) = &*state else {
            return;
        };
        let Some(device) = action
            .strip_prefix("record-mic:")
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|i| devices.get(i))
        else {
            return;
        };
        let channel = *channel;
        let user = user.clone();
        let Some(ffmpeg) = crate::utils::find_ffmpeg().filter(|_| {
            channel != 0
                && user.is_some()
                && crate::plugin_api::extensions::live_context().channel_id == channel
                && crate::api::state::current_user_id() == user
        }) else {
            *state = State::Error("Could not start recording.");
            return;
        };
        let mut input = Command::new(ffmpeg);
        input.args(["-f", FORMAT, "-i", &device.input]);
        let denoise = crate::api::settings_model::get_or("plugins.VoiceMessages.noiseSuppression", true);
        let start = Instant::now();
        *state = State::Recording {
            start,
            last_poll: start,
        };
        let pending = Arc::downgrade(&self.0);
        std::thread::spawn(move || {
            let bytes = capture(input, denoise, || {
                if crate::plugin_api::extensions::live_context().channel_id != channel
                    || crate::api::state::current_user_id() != user
                {
                    return Control::Cancel;
                }
                control(&pending)
            });
            let result = match bytes {
                Ok(bytes) => {
                    let audio = super::metadata(&bytes);
                    State::Ready(
                        json!({"name":"voice-message.ogg", "audio":audio, "bytesBase64":crate::bridge::b64_encode(&bytes)}),
                    )
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => State::Error("Recording cancelled."),
                Err(_) => State::Error("Could not record. Check your microphone and FFmpeg."),
            };
            if let Some(state) = pending.upgrade() {
                *state.lock().unwrap_or_else(|e| e.into_inner()) = result;
            }
        });
    }

    pub(crate) fn status(&self) -> Value {
        match &mut *self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            State::Loading => json!({"loading":true}),
            State::Devices(devices, ..) => json!({"devices":devices.iter().map(|d| &d.name).collect::<Vec<_>>()}),
            State::Recording { start, last_poll } => {
                *last_poll = Instant::now();
                json!({"seconds":start.elapsed().as_secs()})
            }
            State::Finishing => json!({"finishing":true}),
            State::Ready(file) => json!({"file": file.take()}),
            State::Error(message) => json!({"error":message}),
        }
    }
}

fn control(pending: &Weak<Mutex<State>>) -> Control {
    let Some(state) = pending.upgrade() else {
        return Control::Cancel;
    };
    match *state.lock().unwrap_or_else(|e| e.into_inner()) {
        State::Recording { last_poll, .. } if last_poll.elapsed() < Duration::from_secs(3) => Control::Record,
        State::Finishing => Control::Stop,
        _ => Control::Cancel,
    }
}

#[cfg(windows)]
const FORMAT: &str = "dshow";
#[cfg(target_os = "macos")]
const FORMAT: &str = "avfoundation";
#[cfg(target_os = "linux")]
const FORMAT: &str = "pulse";

#[cfg(target_os = "linux")]
fn devices(_: Command) -> io::Result<Vec<Device>> {
    Ok(vec![Device {
        name: "Default microphone".into(),
        input: "default".into(),
    }])
}

#[cfg(any(windows, target_os = "macos"))]
fn devices(mut command: Command) -> io::Result<Vec<Device>> {
    use std::io::Seek;
    command.args([
        "-nostdin",
        "-hide_banner",
        "-f",
        FORMAT,
        "-list_devices",
        "true",
        "-i",
        if cfg!(windows) { "dummy" } else { "" },
    ]);
    let mut log = process::temporary_file()?;
    let child = process::spawn_with(&mut command, Stdio::null(), Stdio::null(), log.try_clone()?.into())?;
    let _ = process::wait_until(child, 8, || false);
    log.rewind()?;
    let mut output = Vec::new();
    log.take(1 << 20).read_to_end(&mut output)?;
    Ok(parse_devices(&String::from_utf8_lossy(&output), cfg!(windows)))
}

#[cfg(any(test, windows, target_os = "macos"))]
fn parse_devices(log: &str, windows: bool) -> Vec<Device> {
    let mut devices = Vec::new();
    let mut audio = false;
    for line in log.lines() {
        let Some((_, text)) = line.split_once("] ") else {
            continue;
        };
        let (name, input) = if windows {
            let Some(name) = text.strip_prefix('"').and_then(|s| s.strip_suffix("\" (audio)")) else {
                continue;
            };
            if name.contains(':') || devices.iter().any(|d: &Device| d.name == name) {
                continue;
            }
            (name, format!("audio={name}"))
        } else {
            if text.contains("AVFoundation") && text.ends_with("devices:") {
                audio = text.contains("audio devices:");
                continue;
            }
            let Some((index, name)) = text.strip_prefix('[').and_then(|s| s.split_once("] ")) else {
                continue;
            };
            if !audio || index.parse::<u32>().is_err() {
                continue;
            }
            (name, format!(":{index}"))
        };
        if !name.is_empty() {
            devices.push(Device {
                name: name.into(),
                input,
            });
        }
    }
    devices
}

#[derive(Clone, Copy, PartialEq)]
enum Control {
    Record,
    Stop,
    Cancel,
}

fn capture(mut input: Command, denoise: bool, mut control: impl FnMut() -> Control) -> io::Result<Vec<u8>> {
    if control() != Control::Record {
        return Err(io::ErrorKind::Interrupted.into());
    }
    input.args([
        "-stdin", "-v", "error", "-nostats", "-map", "0:a:0", "-ac", "1", "-ar", "48000",
    ]);
    if denoise {
        input.args(["-af", "afftdn"]);
    }
    input.args([
        "-t",
        "600",
        "-c:a",
        "libopus",
        "-application",
        "voip",
        "-b:a",
        "64k",
        "-f",
        "ogg",
        "-page_duration",
        "250000",
        "-flush_packets",
        "1",
        "pipe:1",
    ]);
    let mut child = process::spawn_with(&mut input, Stdio::piped(), Stdio::piped(), Stdio::null())?;
    let stream = child.stdout.take().unwrap();
    std::thread::scope(|scope| {
        let output = scope.spawn(move || {
            let mut bytes = Vec::new();
            stream.take(32 << 20).read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        });
        let mut deadline = Instant::now() + Duration::from_secs(610);
        let mut finishing = false;
        let result = loop {
            let action = control();
            if action == Control::Cancel {
                break Err(io::ErrorKind::Interrupted.into());
            }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break Ok(()),
                Ok(Some(status)) => break Err(io::Error::other(status.to_string())),
                Err(err) => break Err(err),
                Ok(None) => {}
            }
            if Instant::now() >= deadline {
                break Err(io::ErrorKind::TimedOut.into());
            }
            if action == Control::Stop && !finishing {
                finishing = true;
                deadline = Instant::now() + Duration::from_secs(3);
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(b"q\n");
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result?;
        let bytes = output.join().map_err(|_| io::Error::other("Recording failed"))??;
        if bytes.len() == 32 << 20 || !bytes.starts_with(b"OggS") || bytes.get(28..36) != Some(b"OpusHead") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    })
}

#[test]
fn voice_recording_offers_only_audio_inputs() {
    let windows = parse_devices(
        r#"[dshow @ 1] "Camera" (video)
[dshow @ 1] "Headset" (audio)
[dshow @ 1] "Headset" (audio)
[dshow @ 1] "Other:video=Camera" (audio)
[dshow @ 1]   Alternative name "device"
[dshow @ 1] "Microphone (USB)" (audio)"#,
        true,
    );
    assert_eq!(
        windows.iter().map(|d| d.input.as_str()).collect::<Vec<_>>(),
        ["audio=Headset", "audio=Microphone (USB)"]
    );
    let mac = parse_devices(
        "[AVFoundation indev @ 1] AVFoundation video devices:\n[AVFoundation indev @ 1] [0] Camera\n[AVFoundation indev @ 1] AVFoundation audio devices:\n[AVFoundation indev @ 1] [2] Headset\n[AVFoundation indev @ 1] [bad] Unknown",
        false,
    );
    assert_eq!(mac.len(), 1);
    assert_eq!(mac[0].input, ":2");
    assert_eq!(mac[0].name, "Headset");
}

#[test]
fn voice_recording_closing_the_modal_also_cancels_a_pending_stop() {
    let start = Instant::now() - Duration::from_secs(5);
    let recorder = Recorder(Arc::new(Mutex::new(State::Recording {
        start,
        last_poll: start,
    })));
    let pending = Arc::downgrade(&recorder.0);
    assert!(control(&pending) == Control::Cancel);
    assert!(recorder.status()["seconds"].as_u64().unwrap() >= 5);
    assert!(control(&pending) == Control::Record);
    recorder.click("record-stop");
    assert!(control(&pending) == Control::Stop);
    assert_eq!(recorder.status(), json!({"finishing":true}));
    drop(recorder);
    assert!(control(&pending) == Control::Cancel);
}

#[test]
fn voice_recording_finishes_and_cancels_synthetic_input() {
    let Some(ffmpeg) = crate::utils::find_ffmpeg() else {
        return;
    };
    for action in [Control::Stop, Control::Cancel] {
        let mut input = Command::new(&ffmpeg);
        input.args([
            "-re",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=550:sample_rate=48000:duration=12",
        ]);
        let start = Instant::now();
        let result = capture(input, true, || {
            if start.elapsed() > Duration::from_millis(1250) {
                action
            } else {
                Control::Record
            }
        });
        assert!(start.elapsed() < Duration::from_secs(6));
        if action == Control::Cancel {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            continue;
        }
        let bytes = result.unwrap();
        let last = bytes.windows(4).rposition(|part| part == b"OggS").unwrap();
        assert_eq!(bytes[last + 5] & 4, 4);
        let audio = super::metadata(&bytes).unwrap();
        assert!((0.1..5.).contains(&audio["duration"].as_f64().unwrap()));
        assert!(!audio["waveform"].as_str().unwrap().is_empty());
    }
}
