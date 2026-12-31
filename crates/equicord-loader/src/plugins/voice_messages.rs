use std::io::{Read, Write};
use std::process::Command;

use serde_json::{Value, json};

use super::download_all_attachments::temporary_file;
use super::voice_message_transcriber::run;

const RATE: usize = 48000;

pub(crate) fn metadata(bytes: &[u8]) -> Option<Value> {
    if bytes.is_empty() || bytes.len() > 32 << 20 {
        return None;
    }
    let mut decoder = Command::new(crate::utils::find_ffmpeg()?);
    decoder.args([
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "pipe",
        "-format_whitelist",
        "ogg,wav,mp3,flac,aac,mov,mp4,m4a,3gp,3g2,mj2,matroska,webm",
        "-i",
        "pipe:0",
        "-map",
        "0:a:0",
        "-t",
        "601",
        "-af",
        "pan=mono|c0=c0",
        "-ar",
        "48000",
        "-f",
        "f32le",
        "pipe:1",
    ]);
    let mut input = temporary_file().ok()?;
    input.write_all(bytes).ok()?;
    let mut pcm = run(&mut decoder, input, 30).ok()?;
    let samples = usize::try_from(pcm.metadata().ok()?.len()).ok()? / 4;
    waveform(&mut pcm, samples)
}

fn waveform(pcm: &mut impl Read, samples: usize) -> Option<Value> {
    if !(1..=RATE * 600).contains(&samples) {
        return None;
    }
    let duration = samples as f64 / RATE as f64;
    let count = ((duration * 10.0) as usize).clamp(32.min(samples), 256);
    let width = samples / count;
    let mut block = vec![0; width * 4];
    let mut bins = vec![0u8; count];
    for bin in &mut bins {
        pcm.read_exact(&mut block).ok()?;
        let mut sum = 0.0;
        for &bytes in block.as_chunks::<4>().0 {
            let sample = f64::from(f32::from_le_bytes(bytes));
            sum += sample * sample;
        }
        *bin = ((sum / width as f64).sqrt() * 255.0) as u32 as u8;
    }
    let peak = f64::from(*bins.iter().max()?);
    if peak > 0.0 {
        let easing = (100.0 * (peak / 255.0).powi(3)).min(1.0);
        let ratio = 1.0 + (255.0 / peak - 1.0) * easing;
        for bin in &mut bins {
            *bin = (f64::from(*bin) * ratio) as u8;
        }
    }
    Some(json!({ "duration": duration, "waveform": crate::bridge::b64_encode(&bins) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_messages_scale_bins_and_keep_silence() {
        let input = [0.0f32, 0.25, -0.5, 0.0].map(f32::to_le_bytes);
        let loud = waveform(&mut input.as_flattened(), 4).unwrap();
        assert_eq!(loud["waveform"], "AH7/AA==");
        let quiet = [0.0f32, 0.0625].map(f32::to_le_bytes);
        assert_eq!(waveform(&mut quiet.as_flattened(), 2).unwrap()["waveform"], "ABM=");
        assert_eq!(waveform(&mut &[0u8; 16][..], 4).unwrap()["waveform"], "AAAAAA==");
    }

    #[test]
    fn voice_messages_only_analyze_the_first_audio_channel() {
        if crate::utils::find_ffmpeg().is_none() {
            return;
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend(192036u32.to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        wav.extend(48000u32.to_le_bytes());
        wav.extend(192000u32.to_le_bytes());
        wav.extend(b"\x04\0\x10\0data");
        wav.extend(192000u32.to_le_bytes());
        for i in 0..48000 {
            wav.extend(if i < 24000 { 0i16 } else { 16384i16 }.to_le_bytes());
            wav.extend(8192i16.to_le_bytes());
        }
        let meta = metadata(&wav).unwrap();
        assert_eq!(meta["duration"], 1.0);
        assert_eq!(meta["waveform"], "AAAAAAAAAAAAAAAAAAAAAP////////////////////8=");
        assert!(metadata(b"not audio").is_none());
    }

    #[test]
    fn voice_messages_bound_bins_and_reject_incomplete_pcm() {
        for (seconds, count) in [(1, 32), (5, 50), (30, 256)] {
            let value = waveform(&mut std::io::repeat(0), RATE * seconds).unwrap();
            assert_eq!(value["duration"], seconds as f64);
            assert_eq!(
                crate::bridge::b64_decode(value["waveform"].as_str().unwrap()).len(),
                count
            );
        }
        assert!(waveform(&mut std::io::empty(), 1).is_none());
        assert!(waveform(&mut std::io::empty(), 0).is_none());
        assert!(waveform(&mut std::io::repeat(0), RATE * 601).is_none());
    }
}
