//! From a script to a clip.
//!
//! The script is sent to the voice server on this machine, which answers
//! with uncompressed audio; the Mac's own converter then makes it an AAC
//! clip in an `.m4a` file, about a tenth of the size. Nothing leaves the
//! machine, and nothing is downloaded: the voice server is given the model
//! as a path on its own disk.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::say;

/// The voice server and the voice.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceConfig {
    /// The voice server's address on this machine's loopback.
    pub url: String,
    /// The voice model, as a directory on this machine.
    pub model: String,
    /// The voice every clip is spoken in: `bf_emma`.
    pub voice: String,
    /// How long one clip may take, the conversion included.
    pub timeout: Duration,
    /// The program that compresses a clip: the Mac's `afconvert`.
    pub converter: String,
}

/// A stored clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clip {
    /// Its length, in milliseconds.
    pub ms: u64,
    /// Its size on disk.
    pub bytes: u64,
}

/// The state of the voice model, as health reports it.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceState {
    Ready,
    /// The model is not on this machine, at the path named.
    Missing(String),
    /// The voice server does not answer.
    NotAnswering,
}

/// The length of WAV audio in milliseconds, from its header.
pub fn wav_ms(wav: &[u8]) -> Option<u64> {
    if wav.len() < 12 || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let u32_at = |i: usize| wav.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64);
    let (mut at, mut byte_rate) = (12, None);
    while at + 8 <= wav.len() {
        let size = u32_at(at + 4)?;
        match &wav[at..at + 4] {
            b"fmt " => byte_rate = u32_at(at + 16),
            b"data" => {
                // A streamed file may not state its length: what follows the
                // header is the audio.
                let held = (wav.len() - at - 8) as u64;
                let audio = if size == 0 || size > held { held } else { size };
                return byte_rate.filter(|r| *r > 0).map(|r| audio * 1000 / r);
            }
            _ => {}
        }
        at += 8 + size as usize + (size as usize & 1);
    }
    None
}

/// Render `script` to a compressed clip at `out`. On any failure nothing is
/// left at `out`, and the reason is returned without the script in it.
pub async fn render(http: &reqwest::Client, voice: &VoiceConfig, script: &str, out: &Path) -> Result<Clip, String> {
    let made = tokio::time::timeout(voice.timeout, make(http, voice, script, out)).await;
    let result = match made {
        Ok(result) => result,
        Err(_) => Err(format!("no clip within {} seconds", voice.timeout.as_secs())),
    };
    if result.is_err() {
        let _ = tokio::fs::remove_file(out).await;
        let _ = tokio::fs::remove_file(out.with_extension("wav")).await;
    }
    result
}

async fn make(http: &reqwest::Client, voice: &VoiceConfig, script: &str, out: &Path) -> Result<Clip, String> {
    let body = json!({
        "model": voice.model,
        "input": say::for_voice(script),
        "voice": voice.voice,
        // Kokoro's language is its voice's first letter: `b` is British.
        "lang_code": voice.voice.chars().next().map(String::from).unwrap_or_default(),
        "response_format": "wav",
    });
    let url = format!("{}/v1/audio/speech", voice.url.trim_end_matches('/'));
    let response = http.post(&url).json(&body).send().await.map_err(|e| if e.is_connect() { "the voice server does not answer".to_string() } else { "the request to the voice server failed".to_string() })?;
    if !response.status().is_success() {
        return Err(format!("the voice server answered {}", response.status().as_u16()));
    }
    let wav = response.bytes().await.map_err(|_| "the voice server's answer broke off".to_string())?;
    let ms = wav_ms(&wav).filter(|ms| *ms > 0).ok_or("the voice server's answer is not audio")?;
    let raw = out.with_extension("wav");
    tokio::fs::write(&raw, &wav).await.map_err(|e| format!("could not write the audio: {}", e.kind()))?;
    let converted = tokio::process::Command::new(&voice.converter)
        .args(["-f", "m4af", "-d", "aac", "-b", "32000"])
        .arg(&raw)
        .arg(out)
        .kill_on_drop(true)
        .output()
        .await;
    let _ = tokio::fs::remove_file(&raw).await;
    match converted {
        Ok(output) if output.status.success() => {}
        Ok(output) => return Err(format!("the converter failed ({})", output.status)),
        Err(e) => return Err(format!("the converter `{}` did not run: {}", voice.converter, e.kind())),
    }
    let bytes = tokio::fs::metadata(out).await.map_err(|e| format!("the clip was not written: {}", e.kind()))?.len();
    Ok(Clip { ms, bytes })
}

/// Whether the voice model is ready: on this machine, with its server
/// answering. Nothing is fetched to find out.
pub async fn state(http: &reqwest::Client, voice: &VoiceConfig) -> VoiceState {
    if !Path::new(&voice.model).exists() {
        return VoiceState::Missing(voice.model.clone());
    }
    let asked = http.get(voice.url.trim_end_matches('/')).timeout(Duration::from_millis(800)).send().await;
    // Any answer, even a refusal of that path, is the server answering.
    if asked.is_ok() { VoiceState::Ready } else { VoiceState::NotAnswering }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV of silence: mono, 16-bit, 24 kHz.
    pub fn silence(seconds: u32) -> Vec<u8> {
        let data = seconds * 24_000 * 2;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&24_000u32.to_le_bytes());
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        wav.resize(wav.len() + data as usize, 0);
        wav
    }

    #[test]
    fn a_clips_length_is_read_from_its_header() {
        assert_eq!(wav_ms(&silence(15)), Some(15_000));
        assert_eq!(wav_ms(&silence(1)), Some(1_000));
        assert_eq!(wav_ms(b"not audio at all"), None);
        assert_eq!(wav_ms(b""), None);
        // A streamed file that does not state its length.
        let mut streamed = silence(2);
        streamed[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(wav_ms(&streamed), Some(2_000));
    }
}
