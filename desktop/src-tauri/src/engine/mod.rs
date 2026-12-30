//! Speech-to-text engines behind one interface.
//!
//! - Whisper runs through whisper.cpp. On macOS it uses Metal, and the Neural
//!   Engine for the encoder when the model's CoreML companion is downloaded.
//! - Parakeet runs through ONNX Runtime.
//! - TinyASR runs on its own Rust runtime, on the CPU.

#[cfg(parakeet)]
mod parakeet;
mod tiny_asr;
mod whisper;

use std::path::Path;

pub use whisper::silence_logs;

use crate::models::{EngineKind, ModelInfo};

enum Loaded {
    Whisper(whisper::Whisper),
    #[cfg(parakeet)]
    Parakeet(parakeet::Parakeet),
    /// Boxed because it is far larger than the others.
    TinyAsr(Box<tiny_asr::TinyAsr>),
}

/// At most one model in memory, with the id it was loaded as.
#[derive(Default)]
pub struct Engine {
    loaded: Option<(&'static str, Loaded)>,
}

impl Engine {
    pub fn loaded_model(&self) -> Option<&'static str> {
        self.loaded.as_ref().map(|(id, _)| *id)
    }

    /// Loads a model unless it is already the loaded one. The previous model is
    /// freed first so two large models are never in memory together.
    pub fn load(&mut self, model: &ModelInfo, path: &Path) -> Result<(), String> {
        if self.loaded_model() == Some(model.id) {
            return Ok(());
        }
        self.loaded = None;
        let loaded = match model.engine {
            EngineKind::Whisper => Loaded::Whisper(whisper::Whisper::load(path)?),
            #[cfg(parakeet)]
            EngineKind::Parakeet => Loaded::Parakeet(parakeet::Parakeet::load(path)?),
            #[cfg(not(parakeet))]
            EngineKind::Parakeet => return Err("Parakeet models don't run on Intel Macs".into()),
            EngineKind::TinyAsr => Loaded::TinyAsr(Box::new(tiny_asr::TinyAsr::load(path)?)),
        };
        self.loaded = Some((model.id, loaded));
        Ok(())
    }

    pub fn unload(&mut self) {
        self.loaded = None;
    }

    /// Transcribes 16 kHz mono audio. `language` is a Whisper code or "auto";
    /// Parakeet detects the language itself, and TinyASR needs one it has, not "auto".
    pub fn transcribe(&mut self, samples: &[f32], language: &str) -> Result<String, String> {
        match &mut self.loaded {
            Some((_, Loaded::Whisper(model))) => model.transcribe(samples, language),
            #[cfg(parakeet)]
            Some((_, Loaded::Parakeet(model))) => model.transcribe(samples),
            Some((_, Loaded::TinyAsr(model))) => model.transcribe(samples, language),
            None => Err("No model loaded".into()),
        }
    }
}
