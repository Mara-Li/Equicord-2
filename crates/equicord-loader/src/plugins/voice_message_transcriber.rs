use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::utils::process::{self, run_until, temporary_file};

const MAX_AUDIO: u64 = 24 << 20;

struct Model {
    file: &'static str,
    bytes: u64,
    sha256: &'static str,
}

struct Job {
    id: String,
    cancelled: AtomicBool,
}

static ACTIVE: Mutex<Option<Arc<Job>>> = Mutex::new(None);

struct Download<'a, R> {
    reader: R,
    cancelled: &'a AtomicBool,
}

impl<R: Read> Read for Download<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(std::io::Error::other("Transcription cancelled"));
        }
        let count = self.reader.read(buffer)?;
        if self.cancelled.load(Ordering::Acquire) {
            return Err(std::io::Error::other("Transcription cancelled"));
        }
        Ok(count)
    }
}

const MODELS: &[(&str, bool, Model)] = &[
    (
        "onnx-community/whisper-base",
        true,
        Model {
            file: "ggml-base-q5_1.bin",
            bytes: 59707625,
            sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        },
    ),
    (
        "onnx-community/whisper-base",
        false,
        Model {
            file: "ggml-base.bin",
            bytes: 147951465,
            sha256: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        },
    ),
    (
        "onnx-community/whisper-large-v3-turbo",
        true,
        Model {
            file: "ggml-large-v3-turbo-q5_0.bin",
            bytes: 574041195,
            sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        },
    ),
    (
        "onnx-community/whisper-large-v3-turbo",
        false,
        Model {
            file: "ggml-large-v3-turbo.bin",
            bytes: 1624555275,
            sha256: "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
        },
    ),
    (
        "onnx-community/whisper-small",
        true,
        Model {
            file: "ggml-small-q5_1.bin",
            bytes: 190085487,
            sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        },
    ),
    (
        "onnx-community/whisper-small",
        false,
        Model {
            file: "ggml-small.bin",
            bytes: 487601967,
            sha256: "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
        },
    ),
    (
        "onnx-community/whisper-tiny",
        true,
        Model {
            file: "ggml-tiny-q5_1.bin",
            bytes: 32152673,
            sha256: "818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7",
        },
    ),
    (
        "onnx-community/whisper-tiny",
        false,
        Model {
            file: "ggml-tiny.bin",
            bytes: 77691713,
            sha256: "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21",
        },
    ),
];

fn model(request: &Value) -> Result<&'static Model, String> {
    let quantized = request["quantized"] == true && request["gpu"] != true;
    MODELS
        .iter()
        .find(|(id, small, _)| request["model"] == *id && *small == quantized)
        .map(|(_, _, model)| model)
        .ok_or_else(|| "Unknown Whisper model".into())
}

impl Model {
    fn path(&self, folder: &Path) -> std::path::PathBuf {
        let manual = folder.join(self.file);
        if manual.is_file() {
            return manual;
        }
        folder.join("cache").join(self.file)
    }

    fn download_prompt(&self, folder: &Path, request: &Value) -> Option<Value> {
        (request["download"] != self.file && !self.path(folder).is_file())
            .then(|| json!({"file":self.file, "bytes":self.bytes}))
    }

    fn save(&self, folder: &Path, mut reader: impl Read) -> Result<(), String> {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let staged = folder.join(format!("{:032x}.part", u128::from_le_bytes(random)));
        let mut file = File::create_new(&staged).map_err(|e| e.to_string())?;
        let result = (move || {
            let mut hash = Sha256::new();
            let mut size = 0;
            let mut buffer = [0; 65536];
            loop {
                let n = reader
                    .read(&mut buffer)
                    .map_err(|_| "Whisper model download interrupted")?;
                if n == 0 {
                    break;
                }
                size += n as u64;
                if size > self.bytes {
                    return Err("Whisper model is larger than expected".to_owned());
                }
                hash.update(&buffer[..n]);
                file.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
            }
            let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
            if size != self.bytes || digest != self.sha256 {
                return Err("Whisper model verification failed".into());
            }
            file.sync_all().map_err(|e| e.to_string())
        })();
        let result = result.and_then(|()| std::fs::rename(&staged, folder.join(self.file)).map_err(|e| e.to_string()));
        if result.is_err() {
            let _ = std::fs::remove_file(staged);
        }
        result
    }
}

fn transcribe(
    request: &Value,
    models: &Path,
    cancelled: &AtomicBool,
    audio: impl FnOnce() -> Result<File, String>,
) -> Result<String, String> {
    let model = model(request)?;
    let path = model.path(models);
    let language = request["language"].as_str().unwrap_or("auto");
    if language != "auto" && (!(2..=3).contains(&language.len()) || !language.bytes().all(|c| c.is_ascii_lowercase())) {
        return Err("Use auto or a Whisper language code such as en".into());
    }
    let cli = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .map(|dir| {
            dir.join(if cfg!(windows) {
                "whisper-cli.exe"
            } else {
                "whisper-cli"
            })
        })
        .find(|path| path.is_file())
        .ok_or("Add whisper.cpp's whisper-cli to PATH and restart Phoenix")?;
    let ffmpeg = crate::utils::find_ffmpeg().ok_or("Add FFmpeg to PATH and restart Phoenix")?;
    let report = |status: &str| {
        if let Some(id) = request["id"].as_str() {
            crate::bridge::dispatch_event("equicord:voice-transcript", json!({"id":id,"status":status}));
        }
    };
    if !path.is_file() {
        if cancelled.load(Ordering::Acquire) {
            return Err("Transcription cancelled".into());
        }
        if request["download"] != model.file {
            return Err(format!("Select {} to download the model", model.file));
        }
        report("Loading Model...");
        let url = format!(
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}",
            model.file
        );
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(4)
            .timeout_global(Some(Duration::from_secs(1200)))
            .build()
            .into();
        let response = agent
            .get(&url)
            .call()
            .map_err(|_| format!("Could not download {}", model.file))?;
        model.save(
            &models.join("cache"),
            Download {
                reader: response.into_body().into_reader(),
                cancelled,
            },
        )?;
    }
    if cancelled.load(Ordering::Acquire) {
        return Err("Transcription cancelled".into());
    }
    report("Downloading Audio...");
    let input = audio()?;
    report("Processing Audio...");
    let mut decoder = Command::new(ffmpeg);
    decoder.args([
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "pipe",
        "-f",
        "ogg",
        "-i",
        "pipe:0",
        "-map",
        "0:a:0",
        "-t",
        "601",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "pcm_s16le",
        "-f",
        "wav",
        "pipe:1",
    ]);
    let wav = run_until(&mut decoder, input, 30, || cancelled.load(Ordering::Acquire))
        .map_err(|_| "FFmpeg could not decode this Ogg voice message")?;
    if wav.metadata().map_err(|e| e.to_string())?.len() > 600 * 32000 + 1024 {
        return Err("Choose a voice message under ten minutes".into());
    }
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let work = std::env::temp_dir().join(format!("equicord-whisper-{:032x}", u128::from_le_bytes(random)));
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let created = std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&work);
    #[cfg(not(unix))]
    let created = std::fs::create_dir(&work);
    created.map_err(|e| e.to_string())?;
    let mut whisper = Command::new(cli);
    whisper
        .current_dir(&work)
        .arg("-m")
        .arg(path)
        .args(["-l", language, "-np", "-of", "transcript", "-f", "-"]);
    if request["gpu"] != true {
        whisper.arg("-ng");
    }
    if request["translate"] == true {
        whisper.arg("-tr");
    }
    report("Transcribing...");
    let result = std::thread::scope(|scope| {
        let mut child = process::spawn(&mut whisper, wav, Stdio::piped()).map_err(|e| e.to_string())?;
        let stdout = child.stdout.take().ok_or("Missing Whisper output")?;
        let worker = scope.spawn(move || process::wait_until(child, 600, || cancelled.load(Ordering::Acquire)));
        let text = read_transcript(stdout, |partial| {
            if !cancelled.load(Ordering::Acquire)
                && let Some(id) = request["id"].as_str()
            {
                crate::bridge::dispatch_event("equicord:voice-transcript", json!({"id":id,"partial":partial}));
            }
        });
        let status = worker.join().map_err(|_| "Whisper stopped unexpectedly")?;
        let text = text?;
        status.map_err(|_| "Whisper failed. Check the model and language settings")?;
        Ok(text)
    });
    let _ = std::fs::remove_file(work.join("transcript.txt"));
    let _ = std::fs::remove_dir(work);
    result
}

fn read_transcript(output: impl Read, mut progress: impl FnMut(&str)) -> Result<String, String> {
    let mut reader = BufReader::new(output.take(65537));
    let mut text = String::new();
    while reader
        .read_line(&mut text)
        .map_err(|_| "Could not read the Whisper transcript")?
        != 0
    {
        if text.len() > 65536 {
            return Err("Whisper transcript exceeds 64 KB".into());
        }
        if reader.buffer().is_empty() && !text.trim().is_empty() {
            progress(text.trim());
        }
    }
    if text.trim().is_empty() {
        return Err("Whisper did not detect speech".into());
    }
    Ok(text.trim().to_owned())
}

fn cached_models(folder: &Path, clear: bool) -> std::io::Result<u64> {
    let cache = folder.join("cache");
    if !cache.try_exists()? || !folder.symlink_metadata()?.is_dir() || !cache.symlink_metadata()?.is_dir() {
        return Ok(0);
    }
    let mut bytes = 0;
    for (_, _, model) in MODELS {
        let file = cache.join(model.file);
        let metadata = match file.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !metadata.is_file() || metadata.len() != model.bytes {
            continue;
        }
        if clear {
            std::fs::remove_file(file)?;
        } else {
            bytes += metadata.len();
        }
    }
    Ok(bytes)
}

pub(super) fn model_cache(args: &Value) -> Result<Value, String> {
    let clear = args[0] == "clear";
    let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if clear && active.is_some() {
        return Err("Wait for transcription to finish before clearing the cache".into());
    }
    cached_models(&crate::home().join("models/whisper"), clear)
        .map(Value::from)
        .map_err(|e| e.to_string())
}

pub(super) fn cancel(args: &Value) -> Result<Value, String> {
    let id = args[0].as_str().ok_or("Missing transcription id")?;
    let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(job) = active.as_ref().filter(|job| job.id == id) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(!job.cancelled.swap(true, Ordering::AcqRel)))
}

pub(super) fn start(args: &Value) -> Result<Value, String> {
    let request = &args[0];
    let url = request["url"].as_str().ok_or("Missing voice attachment")?;
    if !(url.starts_with("https://cdn.discordapp.com/attachments/")
        || url.starts_with("https://media.discordapp.net/attachments/"))
        || crate::api::fetch::origin(url).is_err()
    {
        return Err("Select a Discord voice attachment".into());
    }
    let models = crate::home().join("models/whisper");
    if let Some(prompt) = model(request)?.download_prompt(&models, request) {
        return Ok(prompt);
    }
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if active.is_some() {
        return Ok(Value::Bool(false));
    }
    let job = Arc::new(Job {
        id: request["id"].as_str().ok_or("Missing transcription id")?.to_owned(),
        cancelled: AtomicBool::new(false),
    });
    *active = Some(job.clone());
    let request = request.clone();
    if std::thread::Builder::new()
        .spawn(move || {
            let result = transcribe(&request, &models, &job.cancelled, || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .https_only(true)
                    .max_redirects(0)
                    .proxy(None)
                    .timeout_global(Some(Duration::from_secs(60)))
                    .build()
                    .into();
                let response = agent
                    .get(request["url"].as_str().unwrap_or_default())
                    .call()
                    .map_err(|_| "Could not download the voice attachment")?;
                let mut input = temporary_file().map_err(|e| e.to_string())?;
                let mut reader = Download {
                    reader: response.into_body().into_reader().take(MAX_AUDIO + 1),
                    cancelled: &job.cancelled,
                };
                let size = std::io::copy(&mut reader, &mut input).map_err(|_| "Could not read the voice attachment")?;
                if size > MAX_AUDIO {
                    return Err("Voice attachment exceeds 24 MB".into());
                }
                Ok(input)
            });
            ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).take();
            let data = match result {
                _ if job.cancelled.load(Ordering::Acquire) => json!({"id":job.id, "cancelled":true}),
                Ok(text) => json!({"id":request["id"], "text":text}),
                Err(error) => json!({"id":request["id"], "error":error}),
            };
            crate::bridge::dispatch_event("equicord:voice-transcript", data);
        })
        .is_err()
    {
        active.take();
        return Err("Could not start transcription".into());
    }
    Ok(Value::Bool(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_paths_only_use_supported_whisper_variants() {
        let mut request = json!({"model":"onnx-community/whisper-tiny", "quantized":true, "gpu":false});
        assert_eq!(model(&request).unwrap().file, "ggml-tiny-q5_1.bin");
        request["model"] = json!("onnx-community/whisper-large-v3-turbo");
        assert_eq!(model(&request).unwrap().file, "ggml-large-v3-turbo-q5_0.bin");
        request["gpu"] = json!(true);
        assert_eq!(model(&request).unwrap().file, "ggml-large-v3-turbo.bin");
        request["model"] = json!("../base");
        assert!(model(&request).is_err());
    }

    #[test]
    fn partial_transcripts_keep_complete_lines_and_the_output_limit() {
        let mut updates = Vec::new();
        let first = "First sentence.\r\n";
        let second = "Second sentence.\n";
        let stream = first.as_bytes().chain(second.as_bytes());
        let text = read_transcript(stream, |s| updates.push(s.to_owned())).unwrap();
        assert_eq!(updates, [first.trim(), text.as_str()]);
        assert_eq!(text, "First sentence.\r\nSecond sentence.");
        assert!(read_transcript(std::io::repeat(b'x'), |_| panic!()).is_err());
        assert!(read_transcript(&b"\n "[..], |_| panic!()).is_err());
    }

    #[test]
    fn cancellation_matches_only_the_active_transcription() {
        let job = Arc::new(Job {
            id: "current".into(),
            cancelled: AtomicBool::new(false),
        });
        *ACTIVE.lock().unwrap() = Some(job.clone());
        let stale = cancel(&json!(["previous"])).unwrap();
        let stopped = cancel(&json!(["current"])).unwrap();
        let duplicate = cancel(&json!(["current"])).unwrap();
        ACTIVE.lock().unwrap().take();
        assert_eq!([stale, stopped, duplicate], [false, true, false]);
        let mut stream = Download {
            reader: &b"audio"[..],
            cancelled: &job.cancelled,
        };
        assert!(stream.read(&mut [0; 5]).is_err());
    }

    #[test]
    fn incomplete_or_modified_models_leave_no_files() {
        let dir = std::env::temp_dir().join(format!("eq-model-{}", std::process::id()));
        let model = Model {
            file: "test.bin",
            bytes: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        let stopped = AtomicBool::new(true);
        let stream = Download {
            reader: &b"abc"[..],
            cancelled: &stopped,
        };
        assert!(model.save(&dir, stream).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        for invalid in ["ab", "abd", "abcd"] {
            assert!(model.save(&dir, invalid.as_bytes()).is_err());
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        }
        model.save(&dir, &b"abc"[..]).unwrap();
        let file = dir.join(model.file);
        assert_eq!(std::fs::read(&file).unwrap(), b"abc");
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn clearing_cached_models_preserves_manual_installs_and_unrelated_files() {
        let dir = std::env::temp_dir().join(format!("eq-model-cache-{}", std::process::id()));
        let cache = dir.join("cache");
        assert_eq!(cached_models(&dir, false).unwrap(), 0);
        std::fs::create_dir_all(&cache).unwrap();
        let request = json!({"model":"onnx-community/whisper-tiny","quantized":true});
        let model = model(&request).unwrap();
        let cached = cache.join(model.file);
        File::create_new(&cached).unwrap().set_len(model.bytes).unwrap();
        let manual = dir.join(model.file);
        let other = cache.join("other.bin");
        let partial = cache.join("ggml-base.bin");
        assert_eq!(model.path(&dir), cached);
        assert!(model.download_prompt(&dir, &request).is_none());
        for path in [&manual, &other, &partial] {
            std::fs::write(path, "keep").unwrap();
        }
        assert_eq!(model.path(&dir), manual);
        assert_eq!(cached_models(&dir, false).unwrap(), model.bytes);
        assert_eq!(cached_models(&dir, true).unwrap(), 0);
        assert!(!cached.exists());
        assert_eq!(cached_models(&dir, false).unwrap(), 0);
        for path in [&manual, &other, &partial] {
            assert_eq!(std::fs::read(path).unwrap(), b"keep");
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(cache).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn missing_voice_models_require_the_exact_download_choice() {
        let folder = std::env::temp_dir().join(format!("eq-absent-{}", std::process::id()));
        let mut request = json!({"model":"onnx-community/whisper-small", "download":"ggml-tiny.bin"});
        let model = model(&request).unwrap();
        assert_eq!(
            model.download_prompt(&folder, &request).unwrap(),
            json!({"file":"ggml-small.bin","bytes":487601967})
        );
        request["download"] = json!("ggml-small.bin");
        assert!(model.download_prompt(&folder, &request).is_none());
    }

    #[test]
    fn voice_downloads_reject_other_hosts_and_paths() {
        for url in [
            "https://cdn.discordapp.com.example.org/attachments/1/a.ogg",
            "https://cdn.discordapp.com/avatars/1",
            "file:///test.ogg",
        ] {
            assert!(start(&json!([{"url":url}])).is_err());
        }
    }

    #[test]
    fn transcribes_a_local_ogg_with_whisper_cpp() {
        let Some(dir) = std::env::var_os("EQUICORD_TEST_WHISPER") else {
            return;
        };
        let folder = Path::new(&dir);
        let request = json!({"model":"onnx-community/whisper-tiny","quantized":true,"language":"auto","gpu":false});
        let text = transcribe(&request, folder, &AtomicBool::new(false), || {
            File::open(folder.join("input.ogg")).map_err(|e| e.to_string())
        })
        .unwrap();
        assert!(text.to_lowercase().contains("blue umbrella"), "{text}");
        assert!(text.starts_with("[00:") && text.contains(" --> "), "{text}");
    }
}
