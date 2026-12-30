//! TinyASR: small INT4 transducer models on a pure Rust runtime, on the CPU.

use std::path::Path;

use tinyasr::{DEFAULT_BEAM, Models, Transcription};

use crate::{
    audio::WHISPER_SAMPLE_RATE,
    models::{TINYASR_MODEL_FILE, TINYASR_VAD_FILE},
};

/// Silence added after the recording. Without it, audio that stops right after the
/// last word, as when the hotkey is released, counts as cut off and gets a "...".
/// TinyASR ends a sentence normally after 3 seconds of silence.
const TRAILING_SILENCE: usize = WHISPER_SAMPLE_RATE as usize * 7 / 2;

pub struct TinyAsr {
    models: Models,
}

impl TinyAsr {
    /// `dir` holds the recognizer and the Silero voice activity model.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let mut models =
            Models::load_file(dir.join(TINYASR_MODEL_FILE), dir.join(TINYASR_VAD_FILE))
                .map_err(|e| format!("Couldn't load model: {e}"))?;
        models.set_threads(thread_count());
        Ok(Self { models })
    }

    /// `language` must be one the model has. TinyASR never detects it, so "auto"
    /// is an error.
    pub fn transcribe(&self, samples: &[f32], language: &str) -> Result<String, String> {
        let mut transcription = Transcription::new(&self.models, language, DEFAULT_BEAM)?;
        transcription.push(samples);
        transcription.push(&vec![0.0; TRAILING_SILENCE]);
        transcription.finish();

        let mut text = String::new();
        for word in transcription.flatten() {
            push_word(&mut text, &word.text, word.join);
        }
        Ok(text)
    }
}

/// Adds a word, after a space unless it is `joined` to the one before.
fn push_word(text: &mut String, word: &str, joined: bool) {
    if !joined && !text.is_empty() {
        text.push(' ');
    }
    text.push_str(word);
}

/// The thread count upstream benchmarks with; the model is too small to need more.
fn thread_count() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_spaced_unless_joined() {
        let mut text = String::new();
        push_word(&mut text, "Привіт,", false);
        push_word(&mut text, "сві", false);
        push_word(&mut text, "те.", true);
        assert_eq!(text, "Привіт, світе.");
    }

    #[test]
    fn missing_files_are_an_error() {
        let error = TinyAsr::load(Path::new("/nonexistent/tinyasr")).err();
        assert!(error.is_some_and(|e| e.starts_with("Couldn't load model")));
    }
}
